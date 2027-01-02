//! Deleting and exporting an account, and the limits of open registration.

mod common;

use common::{Server, batch, categories, copies, deck, group, in_group, new_id};
use scrollrack_core::sync::protocol::{
    Changes, DeckCardChange, DeckChange, ErrorCode, GroupChange, MAX_BATCH_CHANGES,
    MAX_COLLECTION_RECORDS, MAX_DECK_CATEGORY_RECORDS, MAX_DECK_SLOT_RECORDS, MAX_DECKS,
    SyncRequest,
};
use scrollrack_core::sync::{ApiError, Client, Transport};
use serde_json::json;
use std::thread;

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
        finish: "nonfoil".into(),
        card_id: card_id.into(),
        oracle_id: card_id.into(),
        quantity,
    }
}

/// An account with a deck of two cards, one of them removed again, both with
/// categories, one of them without any again, two collection entries, one of them empty, and a group of both.
fn fill(client: &Client) -> String {
    let (id, card, gone) = (new_id(), new_id(), new_id());
    let binder = new_id();
    let changes = Changes {
        decks: vec![deck(&id, "Burn")],
        deck_cards: vec![slot(&id, &card, 4), slot(&id, &gone, 1)],
        deck_categories: vec![
            categories(&id, &card, &["Burn", "Removal"]),
            categories(&id, &gone, &["Burn"]),
        ],
        collection: vec![copies(&card, 3), copies(&gone, 1)],
        groups: vec![group(&binder, "Binder")],
        group_cards: vec![in_group(&binder, &card, 2), in_group(&binder, &gone, 1)],
    };
    push(client, changes).unwrap();
    let changes = Changes {
        deck_cards: vec![slot(&id, &gone, 0)],
        deck_categories: vec![categories(&id, &gone, &[])],
        collection: vec![copies(&gone, -1)],
        group_cards: vec![in_group(&binder, &gone, 0)],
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
            "deck_categories WHERE user_id = $1",
            "collection_cards WHERE user_id = $1",
            "card_groups WHERE user_id = $1",
            "group_cards WHERE user_id = $1",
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
fn deleting_an_account_while_it_signs_in_is_no_deadlock() {
    use sqlx::Connection as _;

    let server = Server::start();
    let email = "racing@x.test";
    let (client, _) = server.sign_in(email);
    let reply = server.post("/v1/auth/code", json!({ "email": email }));
    assert_eq!(reply.status, 204, "{}", reply.text);

    // A sign-in half done, as `verify` does it: the code locked first.
    let mut sign_in = server.block_on(server.connect());
    let mut tx = server.block_on(async {
        let mut tx = sign_in.begin().await.unwrap();
        sqlx::query("SELECT 1 FROM login_codes WHERE email = $1 FOR UPDATE")
            .bind(email)
            .execute(&mut *tx)
            .await
            .unwrap();
        tx
    });
    thread::scope(|scope| {
        let deleting = scope.spawn(|| client.delete_account());
        // Until the deletion waits for a lock: ours.
        while server.number(
            "SELECT count(*) FROM pg_stat_activity
             WHERE datname = current_database() AND wait_event_type = 'Lock'",
        ) == 0
        {
            thread::sleep(std::time::Duration::from_millis(10));
        }
        // The rest of the sign-in then goes through rather than deadlock.
        server.block_on(async {
            sqlx::query(
                "INSERT INTO users (id, email) VALUES (gen_random_uuid(), $1)
                 ON CONFLICT (email) DO NOTHING",
            )
            .bind(email)
            .execute(&mut *tx)
            .await
            .unwrap();
            sqlx::query("DELETE FROM login_codes WHERE email = $1")
                .bind(email)
                .execute(&mut *tx)
                .await
                .unwrap();
        });
        server.block_on(tx.commit()).unwrap();
        deleting.join().unwrap().unwrap();
    });
    assert_eq!(server.number("SELECT count(*) FROM users"), 0);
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
    assert_eq!(export.deck_categories.len(), 1);
    assert_eq!(export.deck_categories[0].categories, ["Burn", "Removal"]);
    assert_eq!(export.collection.len(), 1);
    assert_eq!(export.collection[0].quantity, 3);
    let groups: Vec<_> = (export.groups.iter())
        .map(|g| (g.name.as_str(), g.kind.as_str()))
        .collect();
    assert_eq!(groups, [("Binder", "owned")]);
    assert_eq!(export.group_cards.len(), 1);
    assert_eq!(export.group_cards[0].quantity, 2);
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
    assert_eq!(server.number("SELECT count(*) FROM deck_categories"), 0);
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
    use scrollrack_core::collection::{self, Slot};
    use scrollrack_core::sync::testkit;

    let server = Server::start();
    let (ca, account) = server.sign_in("restored@x.test");
    let (cb, _) = server.sign_in("restored@x.test");
    let (a, b) = (testkit::device(), testkit::device());
    testkit::link_device(&a, &account);
    testkit::link_device(&b, &account);
    let card = testkit::card_id;
    collection::add(&a, &Slot::new(card(0)), 1).unwrap();
    scrollrack_core::sync::sync(&a, &ca).unwrap();
    scrollrack_core::sync::sync(&b, &cb).unwrap();
    server.execute(
        "CREATE TABLE backup_users AS SELECT * FROM users;
         CREATE TABLE backup_collection AS SELECT * FROM collection_cards;",
    );

    collection::add(&a, &Slot::new(card(1)), 2).unwrap();
    collection::add(&a, &Slot::new(card(0)), 4).unwrap();
    scrollrack_core::sync::sync(&a, &ca).unwrap();
    scrollrack_core::sync::sync(&b, &cb).unwrap();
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
        scrollrack_core::sync::sync(conn, client).unwrap();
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

#[test]
#[ignore = "needs Postgres: tools/test-server.sh"]
fn a_cursor_ahead_only_resyncs_its_own_account() {
    let server = Server::start();
    let (a, _) = server.sign_in("ahead@x.test");
    let (a2, _) = server.sign_in("ahead@x.test");
    let (b, _) = server.sign_in("bystander@x.test");
    let pull = |client: &Client, cursor, epoch: Option<&String>| {
        client.sync(&SyncRequest {
            cursor,
            batch: None,
            epoch: epoch.cloned(),
        })
    };
    push(
        &a,
        Changes {
            collection: vec![copies(&new_id(), 1)],
            ..Default::default()
        },
    )
    .unwrap();
    let a_page = pull(&a2, 0, None).unwrap();
    let b_page = pull(&b, 0, None).unwrap();
    let server_epoch = || server.number("SELECT hashtext(epoch::text)::bigint FROM server_epoch");
    let before = server_epoch();

    // A device (or anyone with a token) claims to be ahead of the account.
    let bogus = pull(&a, 1_000, Some(&a_page.epoch)).unwrap_err();
    assert_eq!(bogus.code(), Some(ErrorCode::Resync), "{bogus}");

    // The account's other devices hear of it...
    let refused = pull(&a2, a_page.cursor, Some(&a_page.epoch)).unwrap_err();
    assert_eq!(refused.code(), Some(ErrorCode::Resync), "{refused}");
    let again = pull(&a2, 0, None).unwrap();
    assert_ne!(again.epoch, a_page.epoch);
    assert_eq!(again.collection, a_page.collection);
    // ...and nobody else does.
    let still = pull(&b, b_page.cursor, Some(&b_page.epoch)).unwrap();
    assert_eq!(still.epoch, b_page.epoch);
    assert_eq!(server_epoch(), before);
}

#[test]
#[ignore = "needs Postgres: tools/test-server.sh"]
fn removing_what_was_never_there_leaves_nothing() {
    let server = Server::start();
    let (client, _) = server.sign_in("nothing@x.test");
    let id = new_id();
    let new_deck = Changes {
        decks: vec![deck(&id, "Empty")],
        ..Default::default()
    };
    push(&client, new_deck).unwrap();
    for _ in 0..3 {
        let fresh = Changes {
            deck_cards: vec![slot(&id, &new_id(), 0)],
            deck_categories: vec![categories(&id, &new_id(), &[])],
            collection: vec![copies(&new_id(), -5)],
            ..Default::default()
        };
        push(&client, fresh).unwrap();
    }
    assert_eq!(server.number("SELECT count(*) FROM deck_cards"), 0);
    assert_eq!(server.number("SELECT count(*) FROM deck_categories"), 0);
    assert_eq!(server.number("SELECT count(*) FROM collection_cards"), 0);

    // Removing what is there still leaves a row to tell other devices.
    let card = new_id();
    let add = Changes {
        deck_cards: vec![slot(&id, &card, 2)],
        collection: vec![copies(&card, 2)],
        ..Default::default()
    };
    push(&client, add).unwrap();
    let remove = Changes {
        deck_cards: vec![slot(&id, &card, 0)],
        collection: vec![copies(&card, -9)],
        ..Default::default()
    };
    push(&client, remove).unwrap();
    assert_eq!(
        server.number("SELECT count(*) FROM deck_cards WHERE quantity = 0"),
        1
    );
    assert_eq!(
        server.number("SELECT count(*) FROM collection_cards WHERE quantity = 0"),
        1
    );
}

#[test]
#[ignore = "needs Postgres: tools/test-server.sh"]
fn emptied_rows_count_toward_a_limit_of_their_own() {
    let server = Server::start();
    let (client, account) = server.sign_in("churn@x.test");
    let user: uuid::Uuid = account.id.parse().unwrap();
    let id = new_id();
    let (old_slot, old_entry) = (new_id(), new_id());
    let add = Changes {
        decks: vec![deck(&id, "Churn")],
        deck_cards: vec![slot(&id, &old_slot, 1)],
        deck_categories: vec![categories(&id, &old_slot, &["Burn"])],
        collection: vec![copies(&old_entry, 1)],
        ..Default::default()
    };
    push(&client, add).unwrap();
    // Emptied rows, as many add-then-remove rounds would leave, up to the
    // limits.
    server.block_on(async {
        let mut conn = server.connect().await;
        sqlx::query(
            "INSERT INTO deck_cards (user_id, deck_id, board, card_id, finish, oracle_id, quantity,
                                     updated_at, version)
             SELECT $1, $2, 'main', g, 'nonfoil', g, 0, 0, 0
             FROM (SELECT gen_random_uuid() AS g FROM generate_series(2, $3)) s",
        )
        .bind(user)
        .bind(id.parse::<uuid::Uuid>().unwrap())
        .bind(MAX_DECK_SLOT_RECORDS)
        .execute(&mut conn)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO deck_categories (user_id, deck_id, oracle_id, categories, updated_at,
                                          version)
             SELECT $1, $2, gen_random_uuid(), '{}', 0, 0 FROM generate_series(2, $3)",
        )
        .bind(user)
        .bind(id.parse::<uuid::Uuid>().unwrap())
        .bind(MAX_DECK_CATEGORY_RECORDS)
        .execute(&mut conn)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO collection_cards (user_id, card_id, finish, condition, lang, oracle_id,
                                           quantity, updated_at, version)
             SELECT $1, g, 'nonfoil', 'nm', 'en', g, 0, 0, 0
             FROM (SELECT gen_random_uuid() AS g FROM generate_series(2, $2)) s",
        )
        .bind(user)
        .bind(MAX_COLLECTION_RECORDS)
        .execute(&mut conn)
        .await
        .unwrap();
    });

    // Far from the limits on live rows, but no more rows.
    for full in [
        Changes {
            deck_cards: vec![slot(&id, &new_id(), 1)],
            ..Default::default()
        },
        Changes {
            deck_categories: vec![categories(&id, &new_id(), &["Ramp"])],
            ..Default::default()
        },
        Changes {
            collection: vec![copies(&new_id(), 1)],
            ..Default::default()
        },
    ] {
        let refused = push(&client, full).unwrap_err();
        assert_eq!(refused.code(), Some(ErrorCode::AccountFull), "{refused}");
    }
    // Rows already there still change, both ways.
    for quantity in [0, 3] {
        let edit = Changes {
            deck_cards: vec![slot(&id, &old_slot, quantity)],
            deck_categories: vec![match quantity {
                0 => categories(&id, &old_slot, &[]),
                _ => categories(&id, &old_slot, &["Ramp"]),
            }],
            collection: vec![copies(&old_entry, if quantity == 0 { -1 } else { 3 })],
            ..Default::default()
        };
        push(&client, edit).unwrap();
    }
}

#[test]
#[ignore = "needs Postgres: tools/test-server.sh"]
fn a_deleted_group_keeps_only_a_marker() {
    let server = Server::start();
    let (client, _) = server.sign_in("groups@x.test");
    let (id, card) = (new_id(), new_id());
    let pull = |cursor| {
        client
            .sync(&SyncRequest {
                cursor,
                batch: None,
                epoch: None,
            })
            .unwrap()
    };
    let with = |groups, group_cards| Changes {
        groups,
        group_cards,
        ..Default::default()
    };
    push(
        &client,
        with(
            vec![group(&id, "Binder")],
            // One that was never there leaves nothing.
            vec![in_group(&id, &card, 2), in_group(&id, &new_id(), 0)],
        ),
    )
    .unwrap();
    // The kind and the creation time are set once; the name can change.
    let renamed = GroupChange {
        kind: "wanted".into(),
        created_at: 9,
        ..group(&id, "Trades")
    };
    push(&client, with(vec![renamed], vec![])).unwrap();
    let page = pull(0);
    let [row] = page.groups.as_slice() else {
        panic!("{page:?}")
    };
    assert_eq!(
        (row.name.as_str(), row.kind.as_str(), row.created_at),
        ("Trades", "owned", 1)
    );
    assert_eq!(page.group_cards.len(), 1);
    assert_eq!(page.group_cards[0].quantity, 2);

    let delete = GroupChange {
        deleted: true,
        name: None,
        ..group(&id, "")
    };
    push(&client, with(vec![delete], vec![])).unwrap();
    // Late edits don't bring it back.
    push(
        &client,
        with(vec![group(&id, "Back")], vec![in_group(&id, &card, 4)]),
    )
    .unwrap();
    let page = pull(page.cursor);
    assert_eq!(page.groups.len(), 1);
    assert!(page.groups[0].deleted && page.groups[0].name.is_empty());
    assert!(page.group_cards.is_empty());
    assert_eq!(server.number("SELECT count(*) FROM group_cards"), 0);
}
