//! `GET /v1/export`: everything the server keeps for an account.

use mooligan_protocol::{CollectionRow, DeckCardRow, DeckRow, Export, GroupRow};
use uuid::Uuid;

use crate::auth::{self, Session};
use crate::error::ApiResult;
use crate::sync::{GroupCard, group_card_row};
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

    type Deck = (
        Uuid,
        String,
        Option<String>,
        String,
        Option<Uuid>,
        Option<i64>,
        i64,
        i64,
    );
    let decks: Vec<Deck> = sqlx::query_as(
        "SELECT id, name, format, description, banner_card_id, banner_position, created_at,
                updated_at
         FROM decks WHERE user_id = $1 AND NOT deleted ORDER BY created_at, id",
    )
    .bind(user_id)
    .fetch_all(&mut *tx)
    .await?;
    let deck_cards: Vec<(Uuid, String, Uuid, String, Uuid, i64, i64)> = sqlx::query_as(
        "SELECT c.deck_id, c.board, c.card_id, c.finish, c.oracle_id, c.quantity, c.updated_at
         FROM deck_cards c JOIN decks d ON d.user_id = c.user_id AND d.id = c.deck_id
         WHERE c.user_id = $1 AND c.quantity > 0 AND NOT d.deleted
         ORDER BY c.deck_id, c.board, c.card_id, c.finish",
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
    tx.commit().await?;

    Ok(Export {
        account,
        created_at,
        devices: auth::devices(app, session).await?,
        decks: decks
            .into_iter()
            .map(|r| DeckRow {
                id: r.0.to_string(),
                name: r.1,
                format: r.2,
                description: r.3,
                banner_card_id: r.4.map(|id| id.to_string()),
                banner_position: r.5,
                deleted: false,
                created_at: r.6,
                updated_at: r.7,
            })
            .collect(),
        deck_cards: deck_cards
            .into_iter()
            .map(|r| DeckCardRow {
                deck_id: r.0.to_string(),
                board: r.1,
                card_id: r.2.to_string(),
                finish: r.3,
                oracle_id: r.4.to_string(),
                quantity: r.5,
                updated_at: r.6,
            })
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
    })
}
