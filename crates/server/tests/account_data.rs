//! Deleting and exporting an account, and the limits of open registration.

mod common;

use common::{Server, batch, copies, deck, new_id};
use mooligan_core::sync::protocol::{
    Changes, DeckCardChange, DeckChange, ErrorCode, MAX_BATCH_CHANGES, MAX_DECKS, SyncRequest,
};
use mooligan_core::sync::{ApiError, Client, Transport};
use serde_json::json;

fn push(client: &Client, changes: Changes) -> Result<(), ApiError> {
    client
        .sync(&SyncRequest {
            cursor: 0,
            batch: Some(batch(changes)),
            epoch: None,
        })
        .map(drop)
}

fn slot(deck_id: &str, card_id: &str, quantity: i64) -> DeckCardChange {
    DeckCardChange {
        deck_id: deck_id.into(),
        board: "main".into(),
        card_id: card_id.into(),
        oracle_id: card_id.into(),
        quantity,
    }
}

/// An account with a deck of two cards, one of them removed again, and two
/// collection entries, one of them empty.
fn fill(client: &Client) -> String {
    let (id, card, gone) = (new_id(), new_id(), new_id());
    let changes = Changes {
        decks: vec![deck(&id, "Burn")],
        deck_cards: vec![slot(&id, &card, 4), slot(&id, &gone, 1)],
        collection: vec![copies(&card, 3), copies(&gone, 1)],
    };
    push(client, changes).unwrap();
    let changes = Changes {
        deck_cards: vec![slot(&id, &gone, 0)],
        collection: vec![copies(&gone, -1)],
        ..Default::default()
    };
    push(client, changes).unwrap();
    id
}

fn rows_of(server: &Server, user_id: &str) -> i64 {
    let id: uuid::Uuid = user_id.parse().unwrap();
    server.block_on(async {
        let mut conn = server.connect().await;
        let mut total = 0;
        for table in [
            "users WHERE id = $1",
            "sessions WHERE user_id = $1",
            "applied_batches WHERE user_id = $1",
            "decks WHERE user_id = $1",
            "deck_cards WHERE user_id = $1",
            "collection_cards WHERE user_id = $1",
        ] {
            let sql = format!("SELECT count(*) FROM {table}");
            let n: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
                .bind(id)
                .fetch_one(&mut conn)
                .await
                .unwrap();
            total += n;
        }
        total
    })
}

#[test]
#[ignore = "needs Postgres: tools/test-server.sh"]
fn a_deleted_account_leaves_no_rows() {
    let server = Server::start();
    let (client, account) = server.sign_in("gone@x.test");
    let (other_device, _) = server.sign_in("gone@x.test");
    let (neighbor, neighbor_account) = server.sign_in("stays@x.test");
    fill(&client);
    fill(&neighbor);
    assert!(rows_of(&server, &account.id) > 0);
    let neighbor_rows = rows_of(&server, &neighbor_account.id);

    client.delete_account().unwrap();
    assert_eq!(rows_of(&server, &account.id), 0);
    assert_eq!(rows_of(&server, &neighbor_account.id), neighbor_rows);
    for device in [&client, &other_device] {
        let refused = device.account().unwrap_err().code();
        assert_eq!(refused, Some(ErrorCode::Unauthorized));
    }

    // Signing in again starts a new, empty account.
    let (_, again) = server.sign_in("gone@x.test");
    assert_ne!(again.id, account.id);
    assert_eq!((again.decks, again.collection_copies), (0, 0));
}

#[test]
#[ignore = "needs Postgres: tools/test-server.sh"]
fn an_export_has_what_is_there_now() {
    let server = Server::start();
    let (client, account) = server.sign_in("export@x.test");
    server.sign_in("export@x.test");
    let deck_id = fill(&client);
    let dropped = new_id();
    push(
        &client,
        Changes {
            decks: vec![deck(&dropped, "Old")],
            ..Default::default()
        },
    )
    .unwrap();
    push(
        &client,
        Changes {
            decks: vec![DeckChange {
                deleted: true,
                ..deck(&dropped, "Old")
            }],
            ..Default::default()
        },
    )
    .unwrap();

    let export = client.export().unwrap();
    assert_eq!(export.account.id, account.id);
    assert_eq!(export.account.email, "export@x.test");
    assert!(export.created_at > 0);
    assert_eq!(export.devices.len(), 2);
    assert_eq!(export.devices.iter().filter(|d| d.current).count(), 1);
    let decks: Vec<_> = export.decks.iter().map(|d| (&d.id, &d.name)).collect();
    assert_eq!(decks, [(&deck_id, &"Burn".to_string())]);
    assert_eq!(export.deck_cards.len(), 1);
    assert_eq!(export.deck_cards[0].quantity, 4);
    assert_eq!(export.collection.len(), 1);
    assert_eq!(export.collection[0].quantity, 3);
    // Nothing anyone else signed in sees.
    let text = serde_json::to_string(&export).unwrap();
    assert!(!text.contains("token"), "{text}");
}

#[test]
#[ignore = "needs Postgres: tools/test-server.sh"]
fn a_full_account_refuses_growth_but_not_removals() {
    let server = Server::start();
    let (client, account) = server.sign_in("full@x.test");
    let ids: Vec<String> = (0..MAX_DECKS).map(|_| new_id()).collect();
    assert!(MAX_DECKS as usize <= MAX_BATCH_CHANGES);
    let all = ids.iter().map(|id| deck(id, "Deck")).collect();
    push(
        &client,
        Changes {
            decks: all,
            ..Default::default()
        },
    )
    .unwrap();
    let batches_before = server.number("SELECT count(*) FROM applied_batches");

    let one_more = Changes {
        decks: vec![deck(&new_id(), "One too many")],
        collection: vec![copies(&new_id(), 1)],
        ..Default::default()
    };
    let refused = push(&client, one_more).unwrap_err();
    assert_eq!(refused.code(), Some(ErrorCode::AccountFull), "{refused}");
    // Nothing of it stays, not even the batch id.
    assert_eq!(
        server.number("SELECT count(*) FROM applied_batches"),
        batches_before
    );
    assert_eq!(server.number("SELECT count(*) FROM collection_cards"), 0);
    assert_eq!(client.account().unwrap().decks, MAX_DECKS as u64);

    // Edits to what's there and removals go through; then there's room.
    let card = new_id();
    push(
        &client,
        Changes {
            decks: vec![DeckChange {
                name: Some("Renamed".into()),
                ..deck(&ids[0], "")
            }],
            deck_cards: vec![slot(&ids[1], &card, 4)],
            ..Default::default()
        },
    )
    .unwrap();
    push(
        &client,
        Changes {
            decks: vec![DeckChange {
                deleted: true,
                ..deck(&ids[1], "")
            }],
            ..Default::default()
        },
    )
    .unwrap();
    push(
        &client,
        Changes {
            decks: vec![deck(&new_id(), "Fits now")],
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(client.account().unwrap().decks, MAX_DECKS as u64);
    let _ = account;
}

#[test]
#[ignore = "needs Postgres: tools/test-server.sh"]
fn a_deleted_deck_keeps_only_a_marker() {
    let server = Server::start();
    let (client, _) = server.sign_in("marker@x.test");
    let id = fill(&client);
    push(
        &client,
        Changes {
            decks: vec![DeckChange {
                description: Some("A long story".into()),
                ..deck(&id, "Burn")
            }],
            ..Default::default()
        },
    )
    .unwrap();
    push(
        &client,
        Changes {
            decks: vec![DeckChange {
                deleted: true,
                ..deck(&id, "Burn")
            }],
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(server.number("SELECT count(*) FROM deck_cards"), 0);
    assert_eq!(
        server
            .number("SELECT count(*) FROM decks WHERE deleted AND name = '' AND description = ''"),
        1
    );
    // Other devices still hear of the deletion.
    let (other, _) = server.sign_in("marker@x.test");
    let page = other
        .sync(&SyncRequest {
            cursor: 0,
            batch: None,
            epoch: None,
        })
        .unwrap();
    assert_eq!(page.decks.len(), 1);
    assert!(page.decks[0].deleted);
    assert!(page.deck_cards.is_empty());
}

#[test]
#[ignore = "needs Postgres: tools/test-server.sh"]
fn emails_stop_at_the_daily_limit() {
    let server = Server::start_with(|config| config.email_daily_limit = 2);
    for email in ["a@x.test", "b@x.test"] {
        let reply = server.post("/v1/auth/code", json!({ "email": email }));
        assert_eq!(reply.status, 204, "{}", reply.text);
    }
    let reply = server.post("/v1/auth/code", json!({ "email": "c@x.test" }));
    assert_eq!(reply.error(), ErrorCode::RateLimited);
    assert_eq!(server.mails_sent(), 2);
}

/// Sync two devices, the second time after a backup point; go back to that
/// point the way a restore would.
fn restore(after_restore: Option<&'static str>) {
    use mooligan_core::collection::{self, Slot};
    use mooligan_core::sync::testkit;

    let server = Server::start();
    let (ca, account) = server.sign_in("restored@x.test");
    let (cb, _) = server.sign_in("restored@x.test");
    let (a, b) = (testkit::device(), testkit::device());
    testkit::link_device(&a, &account);
    testkit::link_device(&b, &account);
    let card = testkit::card_id;
    collection::add(&a, &Slot::new(card(0)), 1).unwrap();
    mooligan_core::sync::sync(&a, &ca).unwrap();
    mooligan_core::sync::sync(&b, &cb).unwrap();
    server.execute(
        "CREATE TABLE backup_users AS SELECT * FROM users;
         CREATE TABLE backup_collection AS SELECT * FROM collection_cards;",
    );

    collection::add(&a, &Slot::new(card(1)), 2).unwrap();
    collection::add(&a, &Slot::new(card(0)), 4).unwrap();
    mooligan_core::sync::sync(&a, &ca).unwrap();
    mooligan_core::sync::sync(&b, &cb).unwrap();
    server.execute(
        "DELETE FROM collection_cards;
         INSERT INTO collection_cards SELECT * FROM backup_collection;
         UPDATE users u SET version = b.version FROM backup_users b WHERE b.id = u.id;",
    );
    if let Some(sql) = after_restore {
        server.execute(sql);
    }

    collection::add(&b, &Slot::new(card(2)), 1).unwrap();
    for (conn, client) in [(&b, &cb), (&a, &ca), (&b, &cb)] {
        mooligan_core::sync::sync(conn, client).unwrap();
    }
    let want = [(card(0), 1), (card(1), 2), (card(2), 1)];
    for conn in [&a, &b] {
        let mut have: Vec<_> = (testkit::collection_of(conn).into_iter())
            .map(|([id, ..], n)| (id, n))
            .collect();
        have.sort();
        assert_eq!(have, want);
    }
    assert_eq!(
        server.number("SELECT sum(quantity)::bigint FROM collection_cards"),
        4
    );
}

#[test]
#[ignore = "needs Postgres: tools/test-server.sh"]
fn a_restore_with_the_script_converges() {
    restore(Some(include_str!("../../../tools/after-restore.sql")));
}

#[test]
#[ignore = "needs Postgres: tools/test-server.sh"]
fn a_restore_without_the_script_is_noticed() {
    restore(None);
}
