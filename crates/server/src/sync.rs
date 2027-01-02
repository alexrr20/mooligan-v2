//! `POST /v1/sync`. The rules are in [`scrollrack_protocol`].

use scrollrack_protocol::{
    Batch, Changes, CollectionChange, CollectionRow, DeckCardChange, DeckCardRow,
    DeckCategoriesChange, DeckCategoriesRow, DeckChange, DeckRow, ErrorCode, GroupCardChange,
    GroupCardRow, GroupChange, GroupRow, MAX_COLLECTION_ENTRIES, MAX_COLLECTION_RECORDS,
    MAX_DECK_CATEGORY_RECORDS, MAX_DECK_RECORDS, MAX_DECK_SLOT_RECORDS, MAX_DECK_SLOTS, MAX_DECKS,
    MAX_GROUP_CARD_RECORDS, MAX_GROUP_CARDS, MAX_GROUP_RECORDS, MAX_GROUPS, MAX_QUANTITY,
    SyncRequest, SyncResponse,
};
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

use crate::decks;
use crate::error::{ApiError, ApiResult};

/// A page ends early when its text gets this large: 5,000 decks with the
/// longest descriptions would be 400 MB.
const MAX_PAGE_TEXT: i64 = 8 * 1024 * 1024;

pub async fn sync(
    db: &PgPool,
    user_id: Uuid,
    request: &SyncRequest,
    page_rows: usize,
) -> ApiResult<SyncResponse> {
    if request.cursor < 0 {
        return Err(ApiError::new(ErrorCode::Invalid, "bad cursor"));
    }
    let Some(batch) = &request.batch else {
        // Several reads that must agree, without waiting for a writer.
        let mut tx = db
            .begin_with("BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY")
            .await?;
        let account = Account::read(&mut tx, user_id, false).await?;
        let epoch = match check_epoch(request, account) {
            Ok(epoch) => epoch,
            Err(stale) => {
                tx.rollback().await?;
                return Err(stale.handle(db, user_id).await);
            }
        };
        let page = page(
            &mut tx,
            user_id,
            request.cursor,
            page_rows,
            epoch,
            Rows::All,
        )
        .await?;
        tx.commit().await?;
        return Ok(page);
    };
    batch
        .check()
        .map_err(|message| ApiError::new(ErrorCode::Invalid, message))?;
    let mut tx = db.begin().await?;
    // Held to the end: the user's changes happen one batch after another, and
    // nobody can read a version while a lower one is still to come. It also
    // makes the reads below agree.
    let account = Account::read(&mut tx, user_id, true).await?;
    let epoch = match check_epoch(request, account) {
        Ok(epoch) => epoch,
        Err(stale) => {
            // Lets go of the user's row, which `handle` may change.
            tx.rollback().await?;
            return Err(stale.handle(db, user_id).await);
        }
    };
    // Checked: there's an account.
    let version = account.map_or(0, |a| a.version);
    apply_once(&mut tx, user_id, version, batch).await?;
    let page = page(
        &mut tx,
        user_id,
        request.cursor,
        page_rows,
        epoch,
        Rows::All,
    )
    .await?;
    tx.commit().await?;
    Ok(page)
}

/// What [`check_epoch`] needs of the user's row.
#[derive(Clone, Copy)]
struct Account {
    version: i64,
    /// Changes when one of the user's devices turns out to be ahead.
    epoch: Uuid,
    /// Changes after a restore (tools/after-restore.sql).
    server_epoch: Uuid,
}

impl Account {
    /// `None` if the account was deleted just now. With `lock`, holds the
    /// user's row (only theirs: other accounts don't wait for this one).
    /// `NO KEY UPDATE` keeps out other syncs and the account's deletion, but
    /// not `KEY SHARE`: adding a device or a friend, which reference the row,
    /// needn't wait for a long sync.
    async fn read(db: &mut PgConnection, user_id: Uuid, lock: bool) -> sqlx::Result<Option<Self>> {
        let sql = if lock {
            "SELECT u.version, u.epoch, s.epoch FROM users u, server_epoch s
             WHERE u.id = $1 FOR NO KEY UPDATE OF u"
        } else {
            "SELECT u.version, u.epoch, s.epoch FROM users u, server_epoch s WHERE u.id = $1"
        };
        let row: Option<(i64, Uuid, Uuid)> =
            sqlx::query_as(sql).bind(user_id).fetch_optional(db).await?;
        Ok(row.map(|(version, epoch, server_epoch)| Account {
            version,
            epoch,
            server_epoch,
        }))
    }
}

/// Why a request's cursor means nothing any more.
enum Stale {
    SignedOut,
    /// Its epoch is another.
    OtherEpoch,
    /// Its cursor is past the account's version, with the account's epoch
    /// `.0`.
    Ahead(Uuid),
}

/// The epoch to answer with, if the request's cursor still means something.
///
/// The epoch has two halves: the server's, which tools/after-restore.sql
/// changes for every account, and the account's own. A cursor past the
/// account's version is only possible after a restore that didn't change the
/// epoch (the script was forgotten). Then [`Stale::handle`] changes the
/// account's half, so that all its devices hear of it: soon, other writes
/// would carry the account's version past their cursors. Only the account's:
/// anyone can send any cursor.
fn check_epoch(request: &SyncRequest, account: Option<Account>) -> Result<String, Stale> {
    let account = account.ok_or(Stale::SignedOut)?;
    let epoch = format!("{}:{}", account.server_epoch, account.epoch);
    if request.epoch.as_ref().is_some_and(|e| *e != epoch) {
        return Err(Stale::OtherEpoch);
    }
    if request.cursor > account.version {
        return Err(Stale::Ahead(account.epoch));
    }
    Ok(epoch)
}

impl Stale {
    /// The error to answer with, after changing the account's epoch if it's
    /// [`Stale::Ahead`]. Outside the request's transaction, which won't
    /// commit.
    async fn handle(self, db: &PgPool, user_id: Uuid) -> ApiError {
        let resync = || {
            ApiError::new(
                ErrorCode::Resync,
                "the server was restored from a backup; sync from the start",
            )
        };
        match self {
            Stale::SignedOut => ApiError::new(ErrorCode::Unauthorized, "signed out"),
            Stale::OtherEpoch => resync(),
            Stale::Ahead(epoch) => {
                tracing::warn!(
                    "a device of account {user_id} is ahead of the database, which must have \
                     been restored without tools/after-restore.sql; changing the account's epoch"
                );
                // Only once if several devices notice together.
                let changed = sqlx::query(
                    "UPDATE users SET epoch = gen_random_uuid() WHERE id = $1 AND epoch = $2",
                )
                .bind(user_id)
                .bind(epoch)
                .execute(db)
                .await;
                match changed {
                    Ok(_) => resync(),
                    Err(e) => e.into(),
                }
            }
        }
    }
}

async fn apply_once(
    db: &mut PgConnection,
    user_id: Uuid,
    version: i64,
    batch: &Batch,
) -> ApiResult<()> {
    let new = sqlx::query(
        "INSERT INTO applied_batches (user_id, batch_id) VALUES ($1, $2) ON CONFLICT DO NOTHING",
    )
    .bind(user_id)
    .bind(uuid(&batch.id)?)
    .execute(&mut *db)
    .await?;
    if new.rows_affected() == 0 {
        return Ok(());
    }
    let now: i64 =
        sqlx::query_scalar("SELECT (extract(epoch FROM clock_timestamp()) * 1000)::bigint")
            .fetch_one(&mut *db)
            .await?;
    let mut to = Writer {
        db,
        user_id,
        version,
        now,
    };
    let Changes {
        decks,
        deck_cards,
        deck_categories,
        collection,
        groups,
        group_cards,
    } = &batch.changes;
    let before = Usage::of(to.db, user_id, &batch.changes).await?;
    // Decks first: what's in a new deck needs it, and is dropped with one
    // deleted here. Likewise groups.
    to.decks(decks).await?;
    to.deck_cards(deck_cards).await?;
    to.deck_categories(deck_categories).await?;
    to.collection(collection).await?;
    to.groups(groups).await?;
    to.group_cards(group_cards).await?;
    let after = Usage::of(to.db, user_id, &batch.changes).await?;
    if let Some(what) = after.too_much(&before) {
        // The caller's transaction ends without a commit: nothing of the
        // batch stays, not even its id.
        return Err(ApiError::new(
            ErrorCode::AccountFull,
            format!("the account is full: too many {what}"),
        ));
    }
    sqlx::query("UPDATE users SET version = $2 WHERE id = $1")
        .bind(user_id)
        .bind(to.version)
        .execute(to.db)
        .await?;
    Ok(())
}

/// Writes one batch. Each kind of change is a single statement, with a column
/// per array, and every row written gets the next version.
struct Writer<'a> {
    db: &'a mut PgConnection,
    user_id: Uuid,
    /// The last version given out.
    version: i64,
    now: i64,
}

impl Writer<'_> {
    async fn decks(&mut self, changes: &[DeckChange]) -> ApiResult<()> {
        if changes.is_empty() {
            return Ok(());
        }
        let banners = changes
            .iter()
            .map(|c| (c.banner_card_id.as_ref().and_then(|id| id.as_deref())).map(uuid))
            .map(Option::transpose)
            .collect::<ApiResult<Vec<Option<Uuid>>>>()?;
        // The user's lock keeps `old` from changing under us.
        //
        // `published_at` is set the first time a deck is public, and stays.
        let done = sqlx::query(
            "INSERT INTO decks (user_id, id, name, format, description, banner_card_id,
                                banner_position, bracket, public, published_at, deleted,
                                created_at, updated_at, version)
             SELECT $1, c.id,
                    -- A deleted deck only needs to be known as deleted.
                    CASE WHEN c.deleted THEN '' ELSE coalesce(c.name, old.name, '') END,
                    CASE WHEN c.deleted THEN NULL
                         WHEN c.sets_format THEN c.format ELSE old.format END,
                    CASE WHEN c.deleted THEN '' ELSE coalesce(c.description, old.description, '') END,
                    CASE WHEN c.deleted THEN NULL
                         WHEN c.sets_banner THEN c.banner ELSE old.banner_card_id END,
                    CASE WHEN c.deleted THEN NULL
                         WHEN c.sets_position THEN c.position ELSE old.banner_position END,
                    CASE WHEN c.deleted THEN NULL
                         WHEN c.sets_bracket THEN c.bracket ELSE old.bracket END,
                    NOT c.deleted AND coalesce(c.public, old.public, false),
                    CASE WHEN c.deleted THEN NULL
                         WHEN c.public THEN coalesce(old.published_at, $3)
                         ELSE old.published_at END,
                    c.deleted, c.created_at, $3, $2 + row_number() OVER (ORDER BY c.n)
             FROM unnest($4::uuid[], $5::text[], $6::boolean[], $7::text[], $8::text[],
                         $9::boolean[], $10::uuid[], $11::boolean[], $12::bigint[],
                         $13::boolean[], $14::bigint[], $15::boolean[], $16::boolean[],
                         $17::bigint[])
                  WITH ORDINALITY
                  AS c (id, name, sets_format, format, description, sets_banner, banner,
                        deleted, created_at, sets_position, position, public, sets_bracket,
                        bracket, n)
             LEFT JOIN decks old ON old.user_id = $1 AND old.id = c.id
             WHERE old.deleted IS NOT TRUE
             ON CONFLICT (user_id, id) DO UPDATE SET
                 name = excluded.name, format = excluded.format,
                 description = excluded.description,
                 banner_card_id = excluded.banner_card_id,
                 banner_position = excluded.banner_position, bracket = excluded.bracket,
                 public = excluded.public,
                 published_at = excluded.published_at, deleted = excluded.deleted,
                 updated_at = excluded.updated_at, version = excluded.version",
        )
        .bind(self.user_id)
        .bind(self.version)
        .bind(self.now)
        .bind(uuids(changes, |c| &c.id)?)
        .bind(column(changes, |c| c.name.as_deref()))
        .bind(column(changes, |c| c.format.is_some()))
        .bind(column(changes, |c| c.format.as_ref()?.as_deref()))
        .bind(column(changes, |c| c.description.as_deref()))
        .bind(column(changes, |c| c.banner_card_id.is_some()))
        .bind(banners)
        .bind(column(changes, |c| c.deleted))
        .bind(column(changes, |c| c.created_at))
        .bind(column(changes, |c| c.banner_position.is_some()))
        .bind(column(changes, |c| c.banner_position.flatten()))
        .bind(column(changes, |c| c.public))
        .bind(column(changes, |c| c.bracket.is_some()))
        .bind(column(changes, |c| c.bracket.flatten()))
        .execute(&mut *self.db)
        .await?;
        self.version += done.rows_affected().cast_signed();
        // Devices drop what's in a deck they hear is deleted, and changes to it
        // are ignored from now on: nobody needs it.
        let deleted = changes.iter().filter(|c| c.deleted).collect::<Vec<_>>();
        if !deleted.is_empty() {
            let deleted = uuids(&deleted, |c| &c.id)?;
            for sql in [
                "DELETE FROM deck_cards d USING decks k
                 WHERE d.user_id = $1 AND d.deck_id = ANY($2)
                   AND k.user_id = d.user_id AND k.id = d.deck_id AND k.deleted",
                "DELETE FROM deck_categories d USING decks k
                 WHERE d.user_id = $1 AND d.deck_id = ANY($2)
                   AND k.user_id = d.user_id AND k.id = d.deck_id AND k.deleted",
            ] {
                sqlx::query(sql)
                    .bind(self.user_id)
                    .bind(&deleted)
                    .execute(&mut *self.db)
                    .await?;
            }
            decks::forget_decks(self.db, self.user_id, &deleted).await?;
        }
        Ok(())
    }

    async fn deck_cards(&mut self, changes: &[DeckCardChange]) -> ApiResult<()> {
        if changes.is_empty() {
            return Ok(());
        }
        let done = sqlx::query(
            "INSERT INTO deck_cards (user_id, deck_id, board, card_id, finish, oracle_id, quantity,
                                     updated_at, version)
             SELECT $1, c.deck_id, c.board, c.card_id, c.finish, c.oracle_id, c.quantity, $3,
                    $2 + row_number() OVER (ORDER BY c.n)
             FROM unnest($4::uuid[], $5::text[], $6::uuid[], $7::text[], $8::uuid[], $9::bigint[])
                  WITH ORDINALITY AS c (deck_id, board, card_id, finish, oracle_id, quantity, n)
             JOIN decks d ON d.user_id = $1 AND d.id = c.deck_id AND NOT d.deleted
             LEFT JOIN deck_cards old
                  ON old.user_id = $1 AND old.deck_id = c.deck_id AND old.board = c.board
                 AND old.card_id = c.card_id AND old.finish = c.finish
             -- An empty slot is only kept to tell devices of a removal.
             WHERE c.quantity > 0 OR old.quantity IS NOT NULL
             ON CONFLICT (user_id, deck_id, board, card_id, finish) DO UPDATE SET
                 oracle_id = excluded.oracle_id, quantity = excluded.quantity,
                 updated_at = excluded.updated_at, version = excluded.version",
        )
        .bind(self.user_id)
        .bind(self.version)
        .bind(self.now)
        .bind(uuids(changes, |c| &c.deck_id)?)
        .bind(column(changes, |c| c.board.as_str()))
        .bind(uuids(changes, |c| &c.card_id)?)
        .bind(column(changes, |c| c.finish.as_str()))
        .bind(uuids(changes, |c| &c.oracle_id)?)
        .bind(column(changes, |c| c.quantity))
        .execute(&mut *self.db)
        .await?;
        self.version += done.rows_affected().cast_signed();
        Ok(())
    }

    async fn deck_categories(&mut self, changes: &[DeckCategoriesChange]) -> ApiResult<()> {
        if changes.is_empty() {
            return Ok(());
        }
        // As JSON: lists of different lengths don't fit in one array.
        let names = column(changes, |c| {
            serde_json::Value::from(c.categories.as_slice()).to_string()
        });
        let done = sqlx::query(
            "INSERT INTO deck_categories (user_id, deck_id, oracle_id, categories, updated_at,
                                          version)
             SELECT $1, c.deck_id, c.oracle_id,
                    ARRAY(SELECT name FROM jsonb_array_elements_text(c.names::jsonb)
                                           WITH ORDINALITY AS l (name, i) ORDER BY i),
                    $3, $2 + row_number() OVER (ORDER BY c.n)
             FROM unnest($4::uuid[], $5::uuid[], $6::text[])
                  WITH ORDINALITY AS c (deck_id, oracle_id, names, n)
             JOIN decks d ON d.user_id = $1 AND d.id = c.deck_id AND NOT d.deleted
             LEFT JOIN deck_categories old
                  ON old.user_id = $1 AND old.deck_id = c.deck_id AND old.oracle_id = c.oracle_id
             -- An empty list is only kept to tell devices of a removal.
             WHERE c.names <> '[]' OR old.categories IS NOT NULL
             ON CONFLICT (user_id, deck_id, oracle_id) DO UPDATE SET
                 categories = excluded.categories,
                 updated_at = excluded.updated_at, version = excluded.version",
        )
        .bind(self.user_id)
        .bind(self.version)
        .bind(self.now)
        .bind(uuids(changes, |c| &c.deck_id)?)
        .bind(uuids(changes, |c| &c.oracle_id)?)
        .bind(names)
        .execute(&mut *self.db)
        .await?;
        self.version += done.rows_affected().cast_signed();
        Ok(())
    }

    async fn collection(&mut self, changes: &[CollectionChange]) -> ApiResult<()> {
        if changes.is_empty() {
            return Ok(());
        }
        let done = sqlx::query(
            "INSERT INTO collection_cards (user_id, card_id, finish, condition, lang, oracle_id,
                                           quantity, updated_at, version)
             SELECT $1, c.card_id, c.finish, c.condition, c.lang, c.oracle_id,
                    least(greatest(coalesce(old.quantity, 0) + c.delta, 0), $10),
                    $3, $2 + row_number() OVER (ORDER BY c.n)
             FROM unnest($4::uuid[], $5::text[], $6::text[], $7::text[], $8::uuid[], $9::bigint[])
                  WITH ORDINALITY AS c (card_id, finish, condition, lang, oracle_id, delta, n)
             LEFT JOIN collection_cards old
                  ON old.user_id = $1 AND old.card_id = c.card_id AND old.finish = c.finish
                 AND old.condition = c.condition AND old.lang = c.lang
             -- An empty entry is only kept to tell devices of a removal.
             WHERE c.delta > 0 OR old.quantity IS NOT NULL
             ON CONFLICT (user_id, card_id, finish, condition, lang) DO UPDATE SET
                 oracle_id = excluded.oracle_id, quantity = excluded.quantity,
                 updated_at = excluded.updated_at, version = excluded.version",
        )
        .bind(self.user_id)
        .bind(self.version)
        .bind(self.now)
        .bind(uuids(changes, |c| &c.card_id)?)
        .bind(column(changes, |c| c.finish.as_str()))
        .bind(column(changes, |c| c.condition.as_str()))
        .bind(column(changes, |c| c.lang.as_str()))
        .bind(uuids(changes, |c| &c.oracle_id)?)
        .bind(column(changes, |c| c.delta))
        .bind(MAX_QUANTITY)
        .execute(&mut *self.db)
        .await?;
        self.version += done.rows_affected().cast_signed();
        Ok(())
    }

    async fn groups(&mut self, changes: &[GroupChange]) -> ApiResult<()> {
        if changes.is_empty() {
            return Ok(());
        }
        let done = sqlx::query(
            "INSERT INTO card_groups (user_id, id, name, kind, deleted, created_at, updated_at,
                                      version)
             SELECT $1, c.id,
                    CASE WHEN c.deleted THEN '' ELSE coalesce(c.name, old.name, '') END,
                    c.kind, c.deleted, c.created_at, $3, $2 + row_number() OVER (ORDER BY c.n)
             FROM unnest($4::uuid[], $5::text[], $6::text[], $7::boolean[], $8::bigint[])
                  WITH ORDINALITY AS c (id, name, kind, deleted, created_at, n)
             LEFT JOIN card_groups old ON old.user_id = $1 AND old.id = c.id
             WHERE old.deleted IS NOT TRUE
             -- The kind and the creation time stay as they were.
             ON CONFLICT (user_id, id) DO UPDATE SET
                 name = excluded.name, deleted = excluded.deleted,
                 updated_at = excluded.updated_at, version = excluded.version",
        )
        .bind(self.user_id)
        .bind(self.version)
        .bind(self.now)
        .bind(uuids(changes, |c| &c.id)?)
        .bind(column(changes, |c| c.name.as_deref()))
        .bind(column(changes, |c| c.kind.as_str()))
        .bind(column(changes, |c| c.deleted))
        .bind(column(changes, |c| c.created_at))
        .execute(&mut *self.db)
        .await?;
        self.version += done.rows_affected().cast_signed();
        // As the cards of a deleted deck.
        let deleted = changes.iter().filter(|c| c.deleted).collect::<Vec<_>>();
        if !deleted.is_empty() {
            sqlx::query("DELETE FROM group_cards WHERE user_id = $1 AND group_id = ANY($2)")
                .bind(self.user_id)
                .bind(uuids(&deleted, |c| &c.id)?)
                .execute(&mut *self.db)
                .await?;
        }
        Ok(())
    }

    async fn group_cards(&mut self, changes: &[GroupCardChange]) -> ApiResult<()> {
        if changes.is_empty() {
            return Ok(());
        }
        let done = sqlx::query(
            "INSERT INTO group_cards (user_id, group_id, card_id, finish, condition, lang,
                                      oracle_id, quantity, updated_at, version)
             SELECT $1, c.group_id, c.card_id, c.finish, c.condition, c.lang, c.oracle_id,
                    c.quantity, $3, $2 + row_number() OVER (ORDER BY c.n)
             FROM unnest($4::uuid[], $5::uuid[], $6::text[], $7::text[], $8::text[], $9::uuid[],
                         $10::bigint[])
                  WITH ORDINALITY
                  AS c (group_id, card_id, finish, condition, lang, oracle_id, quantity, n)
             JOIN card_groups g ON g.user_id = $1 AND g.id = c.group_id AND NOT g.deleted
             LEFT JOIN group_cards old
                  ON old.user_id = $1 AND old.group_id = c.group_id AND old.card_id = c.card_id
                 AND old.finish = c.finish AND old.condition = c.condition AND old.lang = c.lang
             -- An empty entry is only kept to tell devices of a removal.
             WHERE c.quantity > 0 OR old.quantity IS NOT NULL
             ON CONFLICT (user_id, group_id, card_id, finish, condition, lang) DO UPDATE SET
                 oracle_id = excluded.oracle_id, quantity = excluded.quantity,
                 updated_at = excluded.updated_at, version = excluded.version",
        )
        .bind(self.user_id)
        .bind(self.version)
        .bind(self.now)
        .bind(uuids(changes, |c| &c.group_id)?)
        .bind(uuids(changes, |c| &c.card_id)?)
        .bind(column(changes, |c| c.finish.as_str()))
        .bind(column(changes, |c| c.condition.as_str()))
        .bind(column(changes, |c| c.lang.as_str()))
        .bind(uuids(changes, |c| &c.oracle_id)?)
        .bind(column(changes, |c| c.quantity))
        .execute(&mut *self.db)
        .await?;
        self.version += done.rows_affected().cast_signed();
        Ok(())
    }
}

/// How much of each [storage limit](scrollrack_protocol::MAX_DECKS) an account
/// uses. Only what a batch can change is counted.
#[derive(Debug, Default, PartialEq, Eq)]
struct Usage {
    decks: i64,
    deck_records: i64,
    deck_slots: i64,
    deck_slot_records: i64,
    deck_category_records: i64,
    collection: i64,
    collection_records: i64,
    groups: i64,
    group_records: i64,
    group_cards: i64,
    group_card_records: i64,
}

impl Usage {
    async fn of(db: &mut PgConnection, user_id: Uuid, changes: &Changes) -> sqlx::Result<Usage> {
        let mut usage = Usage::default();
        if !changes.decks.is_empty() {
            (usage.decks, usage.deck_records) = sqlx::query_as(
                "SELECT count(*) FILTER (WHERE NOT deleted), count(*) FROM decks
                 WHERE user_id = $1",
            )
            .bind(user_id)
            .fetch_one(&mut *db)
            .await?;
        }
        if !changes.deck_cards.is_empty() {
            (usage.deck_slots, usage.deck_slot_records) = sqlx::query_as(
                "SELECT count(*) FILTER (WHERE quantity > 0), count(*) FROM deck_cards
                 WHERE user_id = $1",
            )
            .bind(user_id)
            .fetch_one(&mut *db)
            .await?;
        }
        if !changes.deck_categories.is_empty() {
            usage.deck_category_records =
                sqlx::query_scalar("SELECT count(*) FROM deck_categories WHERE user_id = $1")
                    .bind(user_id)
                    .fetch_one(&mut *db)
                    .await?;
        }
        if !changes.collection.is_empty() {
            (usage.collection, usage.collection_records) = sqlx::query_as(
                "SELECT count(*) FILTER (WHERE quantity > 0), count(*) FROM collection_cards
                 WHERE user_id = $1",
            )
            .bind(user_id)
            .fetch_one(&mut *db)
            .await?;
        }
        if !changes.groups.is_empty() {
            (usage.groups, usage.group_records) = sqlx::query_as(
                "SELECT count(*) FILTER (WHERE NOT deleted), count(*) FROM card_groups
                 WHERE user_id = $1",
            )
            .bind(user_id)
            .fetch_one(&mut *db)
            .await?;
        }
        if !changes.group_cards.is_empty() {
            (usage.group_cards, usage.group_card_records) = sqlx::query_as(
                "SELECT count(*) FILTER (WHERE quantity > 0), count(*) FROM group_cards
                 WHERE user_id = $1",
            )
            .bind(user_id)
            .fetch_one(&mut *db)
            .await?;
        }
        Ok(usage)
    }

    /// What went past its limit, if anything did. Something already past it
    /// (the limit was lowered) may stay there, but not grow.
    fn too_much(&self, before: &Usage) -> Option<&'static str> {
        [
            (self.decks, before.decks, MAX_DECKS, "decks"),
            (
                self.deck_records,
                before.deck_records,
                MAX_DECK_RECORDS,
                "decks made and deleted",
            ),
            (
                self.deck_slots,
                before.deck_slots,
                MAX_DECK_SLOTS,
                "cards in decks",
            ),
            (
                self.deck_slot_records,
                before.deck_slot_records,
                MAX_DECK_SLOT_RECORDS,
                "cards in decks, removed ones included",
            ),
            (
                self.deck_category_records,
                before.deck_category_records,
                MAX_DECK_CATEGORY_RECORDS,
                "cards with categories, those without any left included",
            ),
            (
                self.collection,
                before.collection,
                MAX_COLLECTION_ENTRIES,
                "collection entries",
            ),
            (
                self.collection_records,
                before.collection_records,
                MAX_COLLECTION_RECORDS,
                "collection entries, removed ones included",
            ),
            (self.groups, before.groups, MAX_GROUPS, "groups"),
            (
                self.group_records,
                before.group_records,
                MAX_GROUP_RECORDS,
                "groups made and deleted",
            ),
            (
                self.group_cards,
                before.group_cards,
                MAX_GROUP_CARDS,
                "cards in groups",
            ),
            (
                self.group_card_records,
                before.group_card_records,
                MAX_GROUP_CARD_RECORDS,
                "cards in groups, removed ones included",
            ),
        ]
        .into_iter()
        .find(|&(now, then, max, _)| now > max && now > then)
        .map(|(.., what)| what)
    }
}

/// Which of an account's rows a [`page`] is of.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Rows {
    All,
    /// What friends may see: the collection and its groups, no decks.
    Shared,
}

/// The rows after `cursor` with the lowest versions.
pub(crate) async fn page(
    db: &mut PgConnection,
    user_id: Uuid,
    cursor: i64,
    page_rows: usize,
    epoch: String,
    rows: Rows,
) -> sqlx::Result<SyncResponse> {
    // One more than fits, to see whether there's more.
    let next: Vec<(i64, i64)> = sqlx::query_as(
        "(SELECT version, octet_length(name) + octet_length(description)::bigint
          FROM decks WHERE $4 AND user_id = $1 AND version > $2 ORDER BY version LIMIT $3)
         UNION ALL
         (SELECT version, 0 FROM deck_cards
          WHERE $4 AND user_id = $1 AND version > $2 ORDER BY version LIMIT $3)
         UNION ALL
         (SELECT version, octet_length(array_to_string(categories, '')) FROM deck_categories
          WHERE $4 AND user_id = $1 AND version > $2 ORDER BY version LIMIT $3)
         UNION ALL
         (SELECT version, 0 FROM collection_cards
          WHERE user_id = $1 AND version > $2 ORDER BY version LIMIT $3)
         UNION ALL
         (SELECT version, octet_length(name) FROM card_groups
          WHERE user_id = $1 AND version > $2 ORDER BY version LIMIT $3)
         UNION ALL
         (SELECT version, 0 FROM group_cards
          WHERE user_id = $1 AND version > $2 ORDER BY version LIMIT $3)
         ORDER BY version LIMIT $3",
    )
    .bind(user_id)
    .bind(cursor)
    .bind(page_rows as i64 + 1)
    .bind(rows == Rows::All)
    .fetch_all(&mut *db)
    .await?;
    let last = page_end(&next, page_rows);
    let mut page = SyncResponse {
        cursor: last.map_or(cursor, |i| next[i].0),
        more: last.is_some_and(|i| i + 1 < next.len()),
        epoch,
        ..Default::default()
    };
    if last.is_none() {
        return Ok(page);
    }

    if rows == Rows::All {
        let decks: Vec<Deck> = sqlx::query_as(
            "SELECT id, name, format, description, banner_card_id, banner_position, bracket,
                public, deleted, created_at, updated_at
         FROM decks WHERE user_id = $1 AND version > $2 AND version <= $3 ORDER BY version",
        )
        .bind(user_id)
        .bind(cursor)
        .bind(page.cursor)
        .fetch_all(&mut *db)
        .await?;
        page.decks = decks.into_iter().map(deck_row).collect();

        let deck_cards: Vec<DeckCard> = sqlx::query_as(
            "SELECT deck_id, board, card_id, finish, oracle_id, quantity, updated_at
         FROM deck_cards WHERE user_id = $1 AND version > $2 AND version <= $3 ORDER BY version",
        )
        .bind(user_id)
        .bind(cursor)
        .bind(page.cursor)
        .fetch_all(&mut *db)
        .await?;
        page.deck_cards = deck_cards.into_iter().map(deck_card_row).collect();

        let deck_categories: Vec<DeckCategories> = sqlx::query_as(
            "SELECT deck_id, oracle_id, categories, updated_at
         FROM deck_categories WHERE user_id = $1 AND version > $2 AND version <= $3
         ORDER BY version",
        )
        .bind(user_id)
        .bind(cursor)
        .bind(page.cursor)
        .fetch_all(&mut *db)
        .await?;
        page.deck_categories = (deck_categories.into_iter())
            .map(deck_categories_row)
            .collect();
    }

    let collection: Vec<(Uuid, String, String, String, Uuid, i64, i64)> = sqlx::query_as(
        "SELECT card_id, finish, condition, lang, oracle_id, quantity, updated_at
         FROM collection_cards
         WHERE user_id = $1 AND version > $2 AND version <= $3 ORDER BY version",
    )
    .bind(user_id)
    .bind(cursor)
    .bind(page.cursor)
    .fetch_all(&mut *db)
    .await?;
    page.collection = collection
        .into_iter()
        .map(|r| CollectionRow {
            card_id: r.0.to_string(),
            finish: r.1,
            condition: r.2,
            lang: r.3,
            oracle_id: r.4.to_string(),
            quantity: r.5,
            updated_at: r.6,
        })
        .collect();

    let groups: Vec<(Uuid, String, String, bool, i64, i64)> = sqlx::query_as(
        "SELECT id, name, kind, deleted, created_at, updated_at
         FROM card_groups WHERE user_id = $1 AND version > $2 AND version <= $3 ORDER BY version",
    )
    .bind(user_id)
    .bind(cursor)
    .bind(page.cursor)
    .fetch_all(&mut *db)
    .await?;
    page.groups = groups
        .into_iter()
        .map(|r| GroupRow {
            id: r.0.to_string(),
            name: r.1,
            kind: r.2,
            deleted: r.3,
            created_at: r.4,
            updated_at: r.5,
        })
        .collect();

    let group_cards: Vec<GroupCard> = sqlx::query_as(
        "SELECT group_id, card_id, finish, condition, lang, oracle_id, quantity, updated_at
         FROM group_cards WHERE user_id = $1 AND version > $2 AND version <= $3 ORDER BY version",
    )
    .bind(user_id)
    .bind(cursor)
    .bind(page.cursor)
    .fetch_all(&mut *db)
    .await?;
    page.group_cards = group_cards.into_iter().map(group_card_row).collect();
    Ok(page)
}

/// Id, name, format, description, banner, its position, bracket, public,
/// deleted, created at, updated at.
pub(crate) type Deck = (
    Uuid,
    String,
    Option<String>,
    String,
    Option<Uuid>,
    Option<i64>,
    Option<i64>,
    bool,
    bool,
    i64,
    i64,
);

pub(crate) fn deck_row(r: Deck) -> DeckRow {
    DeckRow {
        id: r.0.to_string(),
        name: r.1,
        format: r.2,
        description: r.3,
        banner_card_id: r.4.map(|id| id.to_string()),
        banner_position: r.5,
        bracket: r.6,
        public: r.7,
        deleted: r.8,
        created_at: r.9,
        updated_at: r.10,
    }
}

/// Deck, board, card, finish, Oracle id, quantity, updated at.
pub(crate) type DeckCard = (Uuid, String, Uuid, String, Uuid, i64, i64);

pub(crate) fn deck_card_row(r: DeckCard) -> DeckCardRow {
    DeckCardRow {
        deck_id: r.0.to_string(),
        board: r.1,
        card_id: r.2.to_string(),
        finish: r.3,
        oracle_id: r.4.to_string(),
        quantity: r.5,
        updated_at: r.6,
    }
}

/// Deck, Oracle id, categories, updated at.
pub(crate) type DeckCategories = (Uuid, Uuid, Vec<String>, i64);

pub(crate) fn deck_categories_row(r: DeckCategories) -> DeckCategoriesRow {
    DeckCategoriesRow {
        deck_id: r.0.to_string(),
        oracle_id: r.1.to_string(),
        categories: r.2,
        updated_at: r.3,
    }
}

/// Group, card, finish, condition, language, Oracle id, quantity, updated at.
pub(crate) type GroupCard = (Uuid, Uuid, String, String, String, Uuid, i64, i64);

pub(crate) fn group_card_row(r: GroupCard) -> GroupCardRow {
    GroupCardRow {
        group_id: r.0.to_string(),
        card_id: r.1.to_string(),
        finish: r.2,
        condition: r.3,
        lang: r.4,
        oracle_id: r.5.to_string(),
        quantity: r.6,
        updated_at: r.7,
    }
}

/// Index of the page's last row among `(version, text bytes)` rows: at most
/// `page_rows` of them, and less when their text is too long, but at least
/// one.
fn page_end(rows: &[(i64, i64)], page_rows: usize) -> Option<usize> {
    let mut text = 0;
    let fits = rows
        .iter()
        .take(page_rows)
        .take_while(|(_, bytes)| {
            text += bytes;
            text <= MAX_PAGE_TEXT
        })
        .count();
    rows.len().min(fits.max(1)).checked_sub(1)
}

fn column<'a, C, T>(changes: &'a [C], field: impl Fn(&'a C) -> T) -> Vec<T> {
    changes.iter().map(field).collect()
}

fn uuids<C>(changes: &[C], field: impl Fn(&C) -> &String) -> ApiResult<Vec<Uuid>> {
    changes.iter().map(|c| uuid(field(c))).collect()
}

/// The id a client sent, once `is_uuid` let it through (`Batch::check` does
/// that for a sync).
pub fn uuid(id: &str) -> ApiResult<Uuid> {
    Uuid::try_parse(id).map_err(|_| ApiError::new(ErrorCode::Invalid, "bad id"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_growth_past_a_limit_is_refused() {
        let usage = |collection| Usage {
            collection,
            ..Usage::default()
        };
        let max = MAX_COLLECTION_ENTRIES;
        assert_eq!(usage(max).too_much(&usage(max - 1)), None);
        assert_eq!(
            usage(max + 1).too_much(&usage(max)),
            Some("collection entries")
        );
        // Over a lowered limit: shrinking or staying is fine.
        assert_eq!(usage(max + 5).too_much(&usage(max + 9)), None);
        assert_eq!(usage(max + 5).too_much(&usage(max + 5)), None);
    }

    #[test]
    fn pages_end_on_rows_or_text() {
        let rows = |sizes: &[i64]| (1..).zip(sizes.iter().copied()).collect::<Vec<_>>();
        assert_eq!(page_end(&[], 2), None);
        assert_eq!(page_end(&rows(&[0, 0]), 2), Some(1));
        assert_eq!(page_end(&rows(&[0, 0, 0]), 2), Some(1));
        assert_eq!(page_end(&rows(&[1, MAX_PAGE_TEXT, 0]), 5), Some(0));
        assert_eq!(page_end(&rows(&[MAX_PAGE_TEXT + 1, 0]), 5), Some(0));
    }
}
