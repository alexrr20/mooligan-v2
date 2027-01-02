//! Decks others can see: listing and reading them, views, likes and comments.
//! The rules are in [`scrollrack_protocol`].
//!
//! # Locks
//!
//! Whatever adds a like or a comment first holds the accounts of both the
//! person and the deck's owner, as changes between two people do (see
//! `friends.rs`), then the deck's row `FOR SHARE`. A sync that deletes the
//! deck, or makes it private, either waits for the like or makes it wait and
//! then find the deck gone: none is left on a deleted deck. Rows are removed
//! in one order everywhere, so that two removals never wait for each other.

use scrollrack_protocol::{
    COMMENTS_PER_PAGE, Comment, CommentsPage, DeckStats, ErrorCode, MAX_DECK_SEARCH, NewComment,
    OwnDeckStats, PUBLIC_DECKS_PER_PAGE, Person, PublicDeck, PublicDeckSort, PublicDeckSummary,
    PublicDecksPage, PublicDecksRequest, validate::comment_text, validate::is_uuid,
};
use sqlx::PgConnection;
use uuid::Uuid;

use crate::App;
use crate::error::{ApiError, ApiResult};
use crate::friends::{READ_ONLY, gone, hold_accounts};
use crate::limits::{self, COMMENTS_PER_USER, DECK_VIEWS};
use crate::sync::{
    Deck, DeckCard, DeckCategories, deck_card_row, deck_categories_row, deck_row, uuid,
};

/// Whose deck it is, and its id there.
#[derive(Clone, Copy)]
pub struct Key {
    pub owner: Uuid,
    pub deck: Uuid,
}

/// Views, likes and comments of a deck, as columns. Comments of people its
/// owner blocks don't show, so they don't count either.
macro_rules! stats {
    ($owner:literal, $deck:literal) => {
        concat!(
            "coalesce((SELECT v.views FROM deck_views v
                       WHERE v.owner_id = ", $owner, " AND v.deck_id = ", $deck, "), 0),
             (SELECT count(*) FROM deck_likes l
              WHERE l.owner_id = ", $owner, " AND l.deck_id = ", $deck, "),
             (SELECT count(*) FROM deck_comments c
              WHERE c.owner_id = ", $owner, " AND c.deck_id = ", $deck, "
                AND NOT EXISTS (SELECT 1 FROM blocks b
                                WHERE b.blocker_id = c.owner_id AND b.blocked_id = c.author_id))"
        )
    };
}

/// `POST /v1/decks/public`.
pub async fn list(
    app: &App,
    reader: Uuid,
    request: &PublicDecksRequest,
) -> ApiResult<PublicDecksPage> {
    let search = request.search.trim().to_lowercase();
    if search.contains('\0') || search.chars().count() > MAX_DECK_SEARCH {
        return Err(ApiError::new(ErrorCode::Invalid, "bad search"));
    }
    let sort = match request.sort {
        PublicDeckSort::Newest => "newest",
        PublicDeckSort::Likes => "likes",
        PublicDeckSort::Views => "views",
    };
    type Row = (
        Uuid,
        String,
        Uuid,
        String,
        Option<String>,
        Option<Uuid>,
        i64,
        i64,
        i64,
        i64,
        i64,
    );
    // The page first, then what it shows of each deck.
    let mut rows: Vec<Row> = sqlx::query_as(concat!(
        "SELECT p.user_id, p.username, p.id, p.name, p.format,
                coalesce(p.banner_card_id,
                         (SELECT c.card_id FROM deck_cards c
                          WHERE c.user_id = p.user_id AND c.deck_id = p.id AND c.quantity > 0
                          -- More than 4 is most likely a basic land.
                          ORDER BY c.board <> 'commander', c.board <> 'main', c.quantity > 4,
                                   c.quantity DESC, c.card_id
                          LIMIT 1)),
                (SELECT coalesce(sum(c.quantity), 0)::bigint FROM deck_cards c
                 WHERE c.user_id = p.user_id AND c.deck_id = p.id
                   AND c.board IN ('commander', 'main')),
                coalesce(p.published_at, 0), ",
        stats!("p.user_id", "p.id"),
        " FROM (
             SELECT d.user_id, u.username, d.id, d.name, d.format, d.banner_card_id,
                    d.published_at,
                    row_number() OVER (
                        ORDER BY CASE $4
                                 WHEN 'likes' THEN (SELECT count(*) FROM deck_likes l
                                                    WHERE l.owner_id = d.user_id
                                                      AND l.deck_id = d.id)
                                 WHEN 'views' THEN (SELECT v.views FROM deck_views v
                                                    WHERE v.owner_id = d.user_id
                                                      AND v.deck_id = d.id)
                                 END DESC NULLS LAST,
                                 d.published_at DESC, d.user_id, d.id) AS n
             FROM decks d JOIN users u ON u.id = d.user_id
             WHERE d.public AND NOT d.deleted AND u.username IS NOT NULL
               AND NOT EXISTS (SELECT 1 FROM blocks b
                               WHERE (b.blocker_id = d.user_id AND b.blocked_id = $1)
                                  OR (b.blocker_id = $1 AND b.blocked_id = d.user_id))
               AND (NOT $2 OR EXISTS (SELECT 1 FROM friendships f
                                      WHERE f.user_id = $1 AND f.friend_id = d.user_id))
               AND ($3 = '' OR strpos(lower(d.name), $3) > 0 OR strpos(u.username, $3) > 0)
             ORDER BY n OFFSET $5 LIMIT $6
         ) p ORDER BY p.n",
    ))
    .bind(reader)
    .bind(request.friends)
    .bind(search)
    .bind(sort)
    .bind(i64::from(request.offset))
    // One more than fits, to see whether there's more.
    .bind(PUBLIC_DECKS_PER_PAGE as i64 + 1)
    .fetch_all(&app.db)
    .await?;
    let more = rows.len() > PUBLIC_DECKS_PER_PAGE;
    rows.truncate(PUBLIC_DECKS_PER_PAGE);
    Ok(PublicDecksPage {
        decks: rows
            .into_iter()
            .map(|r| PublicDeckSummary {
                owner: person(r.0, r.1),
                id: r.2.to_string(),
                name: r.3,
                format: r.4,
                cover_card_id: r.5.map(|id| id.to_string()),
                cards: r.6.unsigned_abs(),
                published_at: r.7,
                stats: stats_of((r.8, r.9, r.10)),
            })
            .collect(),
        more,
    })
}

/// `GET /v1/people/{id}/decks/{deck}`, which counts as a view.
pub async fn read(app: &App, reader: Uuid, key: Key) -> ApiResult<PublicDeck> {
    let mut tx = app.db.begin_with(READ_ONLY).await?;
    let username = visible(&mut tx, reader, key, Hold::No).await?;
    let deck: Deck = sqlx::query_as(
        "SELECT id, name, format, description, banner_card_id, banner_position, bracket, public,
                deleted, created_at, updated_at
         FROM decks WHERE user_id = $1 AND id = $2",
    )
    .bind(key.owner)
    .bind(key.deck)
    .fetch_one(&mut *tx)
    .await?;
    let cards: Vec<DeckCard> = sqlx::query_as(
        "SELECT deck_id, board, card_id, finish, oracle_id, quantity, updated_at
         FROM deck_cards WHERE user_id = $1 AND deck_id = $2 AND quantity > 0
         ORDER BY board, card_id, finish",
    )
    .bind(key.owner)
    .bind(key.deck)
    .fetch_all(&mut *tx)
    .await?;
    let categories: Vec<DeckCategories> = sqlx::query_as(
        "SELECT deck_id, oracle_id, categories, updated_at FROM deck_categories c
         WHERE user_id = $1 AND deck_id = $2 AND categories <> '{}'
           -- Not of those that left the deck: they're only kept for its owner.
           AND EXISTS (SELECT 1 FROM deck_cards d
                       WHERE d.user_id = c.user_id AND d.deck_id = c.deck_id
                         AND d.oracle_id = c.oracle_id AND d.quantity > 0)
         ORDER BY oracle_id",
    )
    .bind(key.owner)
    .bind(key.deck)
    .fetch_all(&mut *tx)
    .await?;
    let mut stats = stats(&mut tx, key).await?;
    let liked: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM deck_likes
                        WHERE owner_id = $1 AND deck_id = $2 AND user_id = $3)",
    )
    .bind(key.owner)
    .bind(key.deck)
    .bind(reader)
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;

    if reader != key.owner {
        match count_view(app, reader, key).await {
            Ok(true) => stats.views += 1,
            Ok(false) => {}
            // They get to see the deck all the same.
            Err(e) => tracing::warn!("counting a view failed: {e}"),
        }
    }
    Ok(PublicDeck {
        owner: person(key.owner, username),
        deck: deck_row(deck),
        cards: cards.into_iter().map(deck_card_row).collect(),
        categories: categories.into_iter().map(deck_categories_row).collect(),
        stats,
        liked,
    })
}

/// False if the reader's view was counted already, less than a day ago.
async fn count_view(app: &App, reader: Uuid, key: Key) -> sqlx::Result<bool> {
    let subject = format!("{reader}/{}/{}", key.owner, key.deck);
    if DECK_VIEWS
        .take(&app.db, &app.key, &subject)
        .await?
        .is_none()
    {
        return Ok(false);
    }
    let counted = sqlx::query(
        "INSERT INTO deck_views AS v (owner_id, deck_id, views)
         SELECT user_id, id, 1 FROM decks
         WHERE user_id = $1 AND id = $2 AND NOT deleted FOR SHARE
         ON CONFLICT (owner_id, deck_id) DO UPDATE SET views = v.views + 1",
    )
    .bind(key.owner)
    .bind(key.deck)
    .execute(&app.db)
    .await?;
    limits::clean_up(&app.db).await?;
    Ok(counted.rows_affected() > 0)
}

/// `PUT /v1/people/{id}/decks/{deck}/like`.
pub async fn like(app: &App, user_id: Uuid, key: Key) -> ApiResult<DeckStats> {
    if user_id == key.owner {
        return Err(ApiError::new(ErrorCode::Invalid, "that's your own deck"));
    }
    let mut tx = app.db.begin().await?;
    if !hold_accounts(&mut tx, user_id, key.owner).await? {
        return Err(no_such_deck());
    }
    visible(&mut tx, user_id, key, Hold::Yes).await?;
    sqlx::query(
        "INSERT INTO deck_likes (owner_id, deck_id, user_id) VALUES ($1, $2, $3)
         ON CONFLICT DO NOTHING",
    )
    .bind(key.owner)
    .bind(key.deck)
    .bind(user_id)
    .execute(&mut *tx)
    .await
    .map_err(gone)?;
    let stats = stats(&mut tx, key).await?;
    tx.commit().await?;
    Ok(stats)
}

/// `DELETE /v1/people/{id}/decks/{deck}/like`.
pub async fn unlike(app: &App, user_id: Uuid, key: Key) -> ApiResult<DeckStats> {
    // Also from a deck that can't be seen any more.
    sqlx::query("DELETE FROM deck_likes WHERE owner_id = $1 AND deck_id = $2 AND user_id = $3")
        .bind(key.owner)
        .bind(key.deck)
        .bind(user_id)
        .execute(&app.db)
        .await?;
    let mut tx = app.db.begin_with(READ_ONLY).await?;
    visible(&mut tx, user_id, key, Hold::No).await?;
    let stats = stats(&mut tx, key).await?;
    tx.commit().await?;
    Ok(stats)
}

/// `GET /v1/people/{id}/decks/{deck}/comments`.
pub async fn comments(
    app: &App,
    reader: Uuid,
    key: Key,
    before: Option<i64>,
) -> ApiResult<CommentsPage> {
    let mut tx = app.db.begin_with(READ_ONLY).await?;
    visible(&mut tx, reader, key, Hold::No).await?;
    let mut rows: Vec<(i64, CommentRow)> = sqlx::query_as::<_, SeqCommentRow>(
        "SELECT c.seq, c.id, c.author_id, coalesce(u.username, ''), c.text,
                (extract(epoch FROM c.created_at) * 1000)::bigint
         FROM deck_comments c JOIN users u ON u.id = c.author_id
         WHERE c.owner_id = $1 AND c.deck_id = $2 AND ($4::bigint IS NULL OR c.seq < $4)
           AND NOT EXISTS (SELECT 1 FROM blocks b
                           WHERE b.blocked_id = c.author_id AND b.blocker_id IN ($1, $3))
         ORDER BY c.seq DESC LIMIT $5",
    )
    .bind(key.owner)
    .bind(key.deck)
    .bind(reader)
    .bind(before)
    .bind(COMMENTS_PER_PAGE as i64 + 1)
    .fetch_all(&mut *tx)
    .await?
    .into_iter()
    .map(|(seq, id, author, username, text, at)| (seq, (id, author, username, text, at)))
    .collect();
    tx.commit().await?;
    let more = rows.len() > COMMENTS_PER_PAGE;
    rows.truncate(COMMENTS_PER_PAGE);
    Ok(CommentsPage {
        before: rows.last().map(|(seq, _)| *seq).filter(|_| more),
        comments: rows.into_iter().map(|(_, r)| comment_of(r)).collect(),
    })
}

/// `POST /v1/people/{id}/decks/{deck}/comments`.
pub async fn comment(
    app: &App,
    author: Uuid,
    key: Key,
    comment: &NewComment,
) -> ApiResult<Comment> {
    if !is_uuid(&comment.id) {
        return Err(ApiError::new(ErrorCode::Invalid, "bad comment id"));
    }
    let id = uuid(&comment.id)?;
    let text = comment_text(&comment.text)
        .ok_or_else(|| ApiError::new(ErrorCode::Invalid, "an empty comment, or too long a one"))?;
    if COMMENTS_PER_USER
        .take(&app.db, &app.key, &author.to_string())
        .await?
        .is_none()
    {
        return Err(ApiError::new(
            ErrorCode::RateLimited,
            "too many comments today",
        ));
    }
    let mut tx = app.db.begin().await?;
    if !hold_accounts(&mut tx, author, key.owner).await? {
        return Err(no_such_deck());
    }
    visible(&mut tx, author, key, Hold::Yes).await?;
    let username: Option<String> = sqlx::query_scalar("SELECT username FROM users WHERE id = $1")
        .bind(author)
        .fetch_one(&mut *tx)
        .await?;
    if username.is_none() {
        return Err(ApiError::new(
            ErrorCode::UsernameRequired,
            "pick a username first",
        ));
    }
    sqlx::query(
        "INSERT INTO deck_comments (id, owner_id, deck_id, author_id, text)
         VALUES ($1, $2, $3, $4, $5) ON CONFLICT (id) DO NOTHING",
    )
    .bind(id)
    .bind(key.owner)
    .bind(key.deck)
    .bind(author)
    .bind(text)
    .execute(&mut *tx)
    .await
    .map_err(gone)?;
    // On a retry, the one from before.
    let row: Option<CommentRow> = sqlx::query_as(
        "SELECT c.id, c.author_id, u.username, c.text,
                (extract(epoch FROM c.created_at) * 1000)::bigint
         FROM deck_comments c JOIN users u ON u.id = c.author_id
         WHERE c.id = $1 AND c.owner_id = $2 AND c.deck_id = $3 AND c.author_id = $4",
    )
    .bind(id)
    .bind(key.owner)
    .bind(key.deck)
    .bind(author)
    .fetch_optional(&mut *tx)
    .await?;
    tx.commit().await?;
    row.map(comment_of)
        .ok_or_else(|| ApiError::new(ErrorCode::Invalid, "that comment id is taken"))
}

/// `DELETE /v1/people/{id}/decks/{deck}/comments/{comment}`: by its author or
/// the deck's owner.
pub async fn delete_comment(app: &App, user_id: Uuid, key: Key, id: Uuid) -> ApiResult<()> {
    let deleted = sqlx::query(
        "DELETE FROM deck_comments
         WHERE id = $1 AND owner_id = $2 AND deck_id = $3 AND $4 IN (author_id, owner_id)",
    )
    .bind(id)
    .bind(key.owner)
    .bind(key.deck)
    .bind(user_id)
    .execute(&app.db)
    .await?;
    if deleted.rows_affected() == 0 {
        // Gone already, e.g. on a retry, or not theirs to delete.
        let there: bool =
            sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM deck_comments WHERE id = $1)")
                .bind(id)
                .fetch_one(&app.db)
                .await?;
        if there {
            return Err(ApiError::new(ErrorCode::NotFound, "no such comment"));
        }
    }
    Ok(())
}

/// How the account's public decks are doing, for [`scrollrack_protocol::Social`].
pub async fn own_stats(db: &mut PgConnection, user_id: Uuid) -> sqlx::Result<Vec<OwnDeckStats>> {
    let rows: Vec<(Uuid, i64, i64, i64)> = sqlx::query_as(concat!(
        "SELECT d.id, ",
        stats!("d.user_id", "d.id"),
        " FROM decks d WHERE d.user_id = $1 AND d.public AND NOT d.deleted ORDER BY d.id",
    ))
    .bind(user_id)
    .fetch_all(db)
    .await?;
    Ok(rows
        .into_iter()
        .map(|(id, views, likes, comments)| OwnDeckStats {
            deck_id: id.to_string(),
            stats: stats_of((views, likes, comments)),
        })
        .collect())
}

/// Remove what people did with some decks of `owner`'s, which are deleted.
pub async fn forget_decks(db: &mut PgConnection, owner: Uuid, decks: &[Uuid]) -> sqlx::Result<()> {
    for sql in [
        "DELETE FROM deck_views WHERE owner_id = $1 AND deck_id = ANY($2)",
        "DELETE FROM deck_likes WHERE (owner_id, deck_id, user_id) IN (
             SELECT owner_id, deck_id, user_id FROM deck_likes
             WHERE owner_id = $1 AND deck_id = ANY($2)
             ORDER BY owner_id, deck_id, user_id FOR UPDATE)",
        "DELETE FROM deck_comments WHERE id IN (
             SELECT id FROM deck_comments WHERE owner_id = $1 AND deck_id = ANY($2)
             ORDER BY id FOR UPDATE)",
    ] {
        sqlx::query(sql)
            .bind(owner)
            .bind(decks)
            .execute(&mut *db)
            .await?;
    }
    Ok(())
}

/// Remove the likes and comments an account gave and got, before deleting it
/// (which would remove them too, in any order).
pub async fn forget(db: &mut PgConnection, user_id: Uuid) -> sqlx::Result<()> {
    for sql in [
        "DELETE FROM deck_likes WHERE (owner_id, deck_id, user_id) IN (
             SELECT owner_id, deck_id, user_id FROM deck_likes
             WHERE owner_id = $1 OR user_id = $1
             ORDER BY owner_id, deck_id, user_id FOR UPDATE)",
        "DELETE FROM deck_comments WHERE id IN (
             SELECT id FROM deck_comments WHERE owner_id = $1 OR author_id = $1
             ORDER BY id FOR UPDATE)",
    ] {
        sqlx::query(sql).bind(user_id).execute(&mut *db).await?;
    }
    Ok(())
}

/// Whether [`visible`] keeps the deck as it is until the transaction ends.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Hold {
    Yes,
    No,
}

/// The username of the deck's owner, if `reader` may see the deck: it's
/// theirs, or it's public, has an owner with a name, and neither blocks the
/// other. [`list`] goes by the same.
async fn visible(db: &mut PgConnection, reader: Uuid, key: Key, hold: Hold) -> ApiResult<String> {
    macro_rules! query {
        ($hold:literal) => {
            concat!(
                "SELECT coalesce(u.username, '') FROM decks d JOIN users u ON u.id = d.user_id
                 WHERE d.user_id = $1 AND d.id = $2 AND NOT d.deleted
                   AND (d.user_id = $3
                        OR (d.public AND u.username IS NOT NULL
                            AND NOT EXISTS (
                                SELECT 1 FROM blocks b
                                WHERE (b.blocker_id = $1 AND b.blocked_id = $3)
                                   OR (b.blocker_id = $3 AND b.blocked_id = $1))))",
                $hold
            )
        };
    }
    let sql = match hold {
        Hold::Yes => query!(" FOR SHARE OF d"),
        Hold::No => query!(""),
    };
    sqlx::query_scalar(sql)
        .bind(key.owner)
        .bind(key.deck)
        .bind(reader)
        .fetch_optional(db)
        .await?
        .ok_or_else(no_such_deck)
}

async fn stats(db: &mut PgConnection, key: Key) -> sqlx::Result<DeckStats> {
    let row = sqlx::query_as(concat!("SELECT ", stats!("$1", "$2")))
        .bind(key.owner)
        .bind(key.deck)
        .fetch_one(db)
        .await?;
    Ok(stats_of(row))
}

fn stats_of((views, likes, comments): (i64, i64, i64)) -> DeckStats {
    DeckStats {
        views: views.unsigned_abs(),
        likes: likes.unsigned_abs(),
        comments: comments.unsigned_abs(),
    }
}

/// Id, author, their username, text, written at.
type CommentRow = (Uuid, Uuid, String, String, i64);
/// With its place in the list.
type SeqCommentRow = (i64, Uuid, Uuid, String, String, i64);

fn comment_of((id, author, username, text, created_at): CommentRow) -> Comment {
    Comment {
        id: id.to_string(),
        author: person(author, username),
        text,
        created_at,
    }
}

fn person(id: Uuid, username: String) -> Person {
    Person {
        id: id.to_string(),
        username,
    }
}

/// The same whatever the reason, as for collections that aren't shared.
pub fn no_such_deck() -> ApiError {
    ApiError::new(ErrorCode::NotFound, "no such deck")
}
