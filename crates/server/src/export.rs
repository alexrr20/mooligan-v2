//! `GET /v1/export`: everything the server keeps for an account.

use scrollrack_protocol::{CollectionRow, Export, GivenLike, GroupRow, WrittenComment};
use uuid::Uuid;

use crate::auth::{self, Session};
use crate::error::ApiResult;
use crate::sync::{
    Deck, DeckCard, DeckCategories, GroupCard, deck_card_row, deck_categories_row, deck_row,
    group_card_row,
};
use crate::{App, friends};

pub async fn export(app: &App, session: &Session) -> ApiResult<Export> {
    // Reads that must agree with each other.
    let mut tx = app
        .db
        .begin_with("BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY")
        .await?;
    let user_id = session.user_id;
    let account = auth::account(&mut tx, user_id, &session.email).await?;
    let created_at: i64 = sqlx::query_scalar(
        "SELECT (extract(epoch FROM created_at) * 1000)::bigint FROM users WHERE id = $1",
    )
    .bind(user_id)
    .fetch_one(&mut *tx)
    .await?;

    let decks: Vec<Deck> = sqlx::query_as(
        "SELECT id, name, format, description, banner_card_id, banner_position, bracket, public,
                deleted, created_at, updated_at
         FROM decks WHERE user_id = $1 AND NOT deleted ORDER BY created_at, id",
    )
    .bind(user_id)
    .fetch_all(&mut *tx)
    .await?;
    let deck_cards: Vec<DeckCard> = sqlx::query_as(
        "SELECT c.deck_id, c.board, c.card_id, c.finish, c.oracle_id, c.quantity, c.updated_at
         FROM deck_cards c JOIN decks d ON d.user_id = c.user_id AND d.id = c.deck_id
         WHERE c.user_id = $1 AND c.quantity > 0 AND NOT d.deleted
         ORDER BY c.deck_id, c.board, c.card_id, c.finish",
    )
    .bind(user_id)
    .fetch_all(&mut *tx)
    .await?;
    // Those of deleted decks are gone.
    let deck_categories: Vec<DeckCategories> = sqlx::query_as(
        "SELECT deck_id, oracle_id, categories, updated_at FROM deck_categories
         WHERE user_id = $1 AND categories <> '{}' ORDER BY deck_id, oracle_id",
    )
    .bind(user_id)
    .fetch_all(&mut *tx)
    .await?;
    let collection: Vec<(Uuid, String, String, String, Uuid, i64, i64)> = sqlx::query_as(
        "SELECT card_id, finish, condition, lang, oracle_id, quantity, updated_at
         FROM collection_cards WHERE user_id = $1 AND quantity > 0
         ORDER BY card_id, finish, condition, lang",
    )
    .bind(user_id)
    .fetch_all(&mut *tx)
    .await?;
    let groups: Vec<(Uuid, String, String, i64, i64)> = sqlx::query_as(
        "SELECT id, name, kind, created_at, updated_at
         FROM card_groups WHERE user_id = $1 AND NOT deleted ORDER BY created_at, id",
    )
    .bind(user_id)
    .fetch_all(&mut *tx)
    .await?;
    // Those of deleted groups are gone.
    let group_cards: Vec<GroupCard> = sqlx::query_as(
        "SELECT group_id, card_id, finish, condition, lang, oracle_id, quantity, updated_at
         FROM group_cards WHERE user_id = $1 AND quantity > 0
         ORDER BY group_id, card_id, finish, condition, lang",
    )
    .bind(user_id)
    .fetch_all(&mut *tx)
    .await?;
    let social = friends::read_social(&mut tx, user_id, false)
        .await?
        .unwrap_or_default();
    let comments: Vec<(Uuid, Uuid, String, i64)> = sqlx::query_as(
        "SELECT owner_id, deck_id, text, (extract(epoch FROM created_at) * 1000)::bigint
         FROM deck_comments WHERE author_id = $1 ORDER BY seq DESC",
    )
    .bind(user_id)
    .fetch_all(&mut *tx)
    .await?;
    let likes: Vec<(Uuid, Uuid, i64)> = sqlx::query_as(
        "SELECT owner_id, deck_id, (extract(epoch FROM created_at) * 1000)::bigint
         FROM deck_likes WHERE user_id = $1 ORDER BY created_at DESC, owner_id, deck_id",
    )
    .bind(user_id)
    .fetch_all(&mut *tx)
    .await?;
    tx.commit().await?;

    Ok(Export {
        account,
        created_at,
        devices: auth::devices(app, session).await?,
        decks: decks.into_iter().map(deck_row).collect(),
        deck_cards: deck_cards.into_iter().map(deck_card_row).collect(),
        deck_categories: (deck_categories.into_iter())
            .map(deck_categories_row)
            .collect(),
        collection: collection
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
            .collect(),
        groups: groups
            .into_iter()
            .map(|r| GroupRow {
                id: r.0.to_string(),
                name: r.1,
                kind: r.2,
                deleted: false,
                created_at: r.3,
                updated_at: r.4,
            })
            .collect(),
        group_cards: group_cards.into_iter().map(group_card_row).collect(),
        social,
        comments: comments
            .into_iter()
            .map(|r| WrittenComment {
                owner_id: r.0.to_string(),
                deck_id: r.1.to_string(),
                text: r.2,
                created_at: r.3,
            })
            .collect(),
        likes: likes
            .into_iter()
            .map(|r| GivenLike {
                owner_id: r.0.to_string(),
                deck_id: r.1.to_string(),
                created_at: r.2,
            })
            .collect(),
    })
}
