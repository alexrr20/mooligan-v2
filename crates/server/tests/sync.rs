//! Sync over HTTP on a real database.

mod common;

use std::collections::HashSet;
use std::thread;

use common::{Call, Server, batch, categories, copies, deck, new_id};
use scrollrack_core::sync::protocol::{
    Changes, DeckCardChange, DeckChange, ErrorCode, MAX_BATCH_CHANGES, MAX_DECK_DESCRIPTION,
    MAX_PAGE_ROWS, MAX_QUANTITY, SyncRequest, SyncResponse,
};
use scrollrack_core::sync::{self, Client, Transport, testkit};
use scrollrack_server::App;
use serde_json::json;

fn push(client: &Client, changes: Changes) -> SyncResponse {
    client
        .sync(&SyncRequest {
            cursor: 0,
            batch: Some(batch(changes)),
            epoch: None,
        })
        .unwrap()
}

fn pull(client: &Client, cursor: i64) -> SyncResponse {
    client
        .sync(&SyncRequest {
            cursor,
            batch: None,
            epoch: None,
        })
        .unwrap()
}

/// Rows in a page, and its cursor.
fn rows_of(page: &SyncResponse) -> (usize, i64) {
    (page.rows(), page.cursor)
}

fn cards(deck_id: &str, card_id: &str, quantity: i64) -> Changes {
    Changes {
        deck_cards: vec![DeckCardChange {
            deck_id: deck_id.into(),
            board: "main".into(),
            finish: "nonfoil".into(),
            card_id: card_id.into(),
            oracle_id: card_id.into(),
            quantity,
        }],
        ..Default::default()
    }
}

fn categorized(deck_id: &str, oracle_id: &str, names: &[&str]) -> Changes {
    Changes {
        deck_categories: vec![categories(deck_id, oracle_id, names)],
        ..Default::default()
    }
}

fn decks(decks: Vec<DeckChange>) -> Changes {
    Changes {
        decks,
        ..Default::default()
    }
}

fn collection(collection: Vec<sync::protocol::CollectionChange>) -> Changes {
    Changes {
        collection,
        ..Default::default()
    }
}

/// The core's randomized checks, many accounts at a time.
fn converge(server: &Server, seeds: std::ops::Range<u64>, steps: usize) {
    let seeds = std::sync::Mutex::new(seeds);
    thread::scope(|s| {
        for _ in 0..8 {
            s.spawn(|| {
                loop {
                    let Some(seed) = seeds.lock().unwrap().next() else {
                        break;
                    };
                    let email = format!("seed{seed}@x.test");
                    let signed_in: Vec<_> =
                        (0..2 + seed % 3).map(|_| server.sign_in(&email)).collect();
                    let account = signed_in[0].1.clone();
                    let clients: Vec<Client> = signed_in.into_iter().map(|s| s.0).collect();
                    let additive = seed % 2 == 0;
                    testkit::check_convergence(&account, &clients, seed, steps, additive);
                }
            });
        }
    });
}

#[test]
#[ignore = "needs Postgres: tools/test-server.sh"]
fn devices_converge() {
    converge(&Server::start(), 0..200, 60);
}

#[test]
#[ignore = "needs Postgres: tools/test-server.sh"]
fn devices_converge_over_small_pages() {
    converge(&Server::with_page_rows(3), 1000..1200, 60);
}

/// Devices syncing at the very same time, through two instances.
#[test]
#[ignore = "needs Postgres: tools/test-server.sh"]
fn parallel_syncs_lose_nothing() {
    const DEVICES: usize = 6;
    const ROUNDS: i64 = 15;
    let server = Server::with_page_rows(4);
    let other = server.second_instance();
    let signed_in: Vec<_> = (0..DEVICES)
        .map(|i| {
            let (token, account) = {
                // The limit on codes per hour isn't what this is about.
                server.execute("DELETE FROM rate_limits");
                server.sign_in_for_token("a@x.test")
            };
            let url = if i % 2 == 0 { &server.url } else { &other };
            (Client::new(url).unwrap().with_token(token), account)
        })
        .collect();
    let start = std::sync::Barrier::new(DEVICES);
    let done = std::sync::Barrier::new(DEVICES);
    let ends: Vec<_> = thread::scope(|s| {
        let devices: Vec<_> = signed_in
            .iter()
            .enumerate()
            .map(|(i, (client, account))| {
                let (start, done) = (&start, &done);
                s.spawn(move || {
                    let conn = testkit::device();
                    testkit::link_device(&conn, account);
                    start.wait();
                    for round in 0..ROUNDS {
                        // One slot everyone adds to, one of several others,
                        // and a deck of one's own.
                        for card in [0, 1 + (round as usize + i) % (testkit::CARDS - 1)] {
                            let slot =
                                scrollrack_core::collection::Slot::new(testkit::card_id(card));
                            scrollrack_core::collection::add(&conn, &slot, 1).unwrap();
                        }
                        if round == 0 {
                            let name = format!("Deck {i}");
                            scrollrack_core::decks::create_deck(&conn, &name, None).unwrap();
                        }
                        sync::sync(&conn, client).unwrap();
                    }
                    done.wait();
                    sync::sync(&conn, client).unwrap();
                    (testkit::collection_of(&conn), testkit::decks_of(&conn))
                })
            })
            .collect();
        devices.into_iter().map(|d| d.join().unwrap()).collect()
    });
    for end in &ends {
        assert_eq!(end, &ends[0]);
    }
    let (collection, decks) = &ends[0];
    assert_eq!(
        collection.values().sum::<i64>(),
        2 * ROUNDS * DEVICES as i64
    );
    assert_eq!(decks.len(), DEVICES);
    // Each change has a version of its own.
    assert_eq!(
        server.number("SELECT version FROM users"),
        2 * ROUNDS * DEVICES as i64 + DEVICES as i64
    );
}

/// Someone who only pulls while others push never skips a row: whatever
/// cursor they have, all rows up to it are visible.
#[test]
#[ignore = "needs Postgres: tools/test-server.sh"]
fn pulls_during_pushes_skip_nothing() {
    let server = Server::with_page_rows(7);
    let (reader, _) = server.sign_in("a@x.test");
    let writers: Vec<Client> = (0..3).map(|_| server.sign_in("a@x.test").0).collect();
    let ids: Vec<Vec<String>> = (0..3)
        .map(|_| (0..300).map(|_| new_id()).collect())
        .collect();
    let seen = thread::scope(|s| {
        for (client, ids) in writers.iter().zip(&ids) {
            s.spawn(|| {
                for ids in ids.chunks(5) {
                    push(
                        client,
                        collection(ids.iter().map(|id| copies(id, 1)).collect()),
                    );
                }
            });
        }
        let mut seen = HashSet::new();
        let mut cursor = 0;
        while seen.len() < 900 {
            let page = pull(&reader, cursor);
            assert!(page.collection.len() <= 7);
            assert_eq!(page.cursor - cursor, page.collection.len() as i64);
            cursor = page.cursor;
            seen.extend(page.collection.into_iter().map(|r| r.card_id));
            assert!(cursor < 900 || seen.len() == 900, "rows were skipped");
        }
        seen
    });
    assert_eq!(seen, ids.into_iter().flatten().collect());
}

#[test]
#[ignore = "needs Postgres: tools/test-server.sh"]
fn a_large_account_comes_in_pages() {
    let server = Server::start();
    let (client, _) = server.sign_in("a@x.test");
    let deck_id = new_id();
    push(&client, decks(vec![deck(&deck_id, "Big")]));
    let mut sent: HashSet<String> = HashSet::new();
    for _ in 0..6 {
        let ids: Vec<String> = (0..MAX_BATCH_CHANGES).map(|_| new_id()).collect();
        push(
            &client,
            collection(ids.iter().map(|id| copies(id, 1)).collect()),
        );
        sent.extend(ids);
    }
    let card = new_id();
    push(&client, cards(&deck_id, &card, 4));

    let (other, account) = server.sign_in("a@x.test");
    assert_eq!((account.decks, account.collection_copies), (1, 12_000));
    let mut got = HashSet::new();
    let (mut cursor, mut pages) = (0, 0);
    loop {
        let page = pull(&other, cursor);
        let rows = page.decks.len() + page.deck_cards.len() + page.collection.len();
        assert_eq!(rows, if page.more { MAX_PAGE_ROWS } else { 2002 });
        assert!(page.cursor > cursor);
        assert_eq!(page.decks.len(), usize::from(pages == 0));
        assert_eq!(page.deck_cards.len(), usize::from(!page.more));
        got.extend(page.collection.into_iter().map(|r| r.card_id));
        (cursor, pages) = (page.cursor, pages + 1);
        if !page.more {
            break;
        }
    }
    assert_eq!(pages, 3);
    assert_eq!(got, sent);
    let end = pull(&other, cursor);
    assert_eq!(
        end,
        SyncResponse {
            cursor,
            epoch: end.epoch.clone(),
            ..Default::default()
        }
    );
}

/// Long descriptions make pages shorter, and nothing gets lost.
#[test]
#[ignore = "needs Postgres: tools/test-server.sh"]
fn a_page_of_long_text_ends_early() {
    let server = Server::start();
    let (client, _) = server.sign_in("a@x.test");
    let description = "🂡".repeat(MAX_DECK_DESCRIPTION);
    for _ in 0..3 {
        let long = |_| DeckChange {
            description: Some(description.clone()),
            ..deck(&new_id(), "Long")
        };
        push(&client, decks((0..80).map(long).collect()));
    }
    let (mut cursor, mut pages, mut count) = (0, 0, 0);
    loop {
        let page = pull(&client, cursor);
        assert!(page.decks.len() <= 105, "{}", page.decks.len());
        assert!(page.decks.iter().all(|d| d.description == description));
        (cursor, pages, count) = (page.cursor, pages + 1, count + page.decks.len());
        if !page.more {
            break;
        }
    }
    assert_eq!((pages, count), (3, 240));
}

#[test]
#[ignore = "needs Postgres: tools/test-server.sh"]
fn a_batch_applies_once() {
    let server = Server::start();
    let (client, _) = server.sign_in("a@x.test");
    let card = new_id();
    let request = SyncRequest {
        cursor: 0,
        batch: Some(batch(collection(vec![copies(&card, 2)]))),
        epoch: None,
    };
    let first = client.sync(&request).unwrap();
    assert_eq!(first.collection[0].quantity, 2);
    // All at once, and again after that.
    thread::scope(|s| {
        for _ in 0..8 {
            s.spawn(|| assert_eq!(client.sync(&request).unwrap(), first));
        }
    });
    // Someone else may use the same id.
    let (other, _) = server.sign_in("b@x.test");
    assert_eq!(other.sync(&request).unwrap().collection[0].quantity, 2);
    assert_eq!(client.sync(&request).unwrap(), first);
}

#[test]
#[ignore = "needs Postgres: tools/test-server.sh"]
fn fields_merge_and_deletes_win() {
    let server = Server::start();
    let (client, _) = server.sign_in("a@x.test");
    let (id, card) = (new_id(), new_id());
    let change = |change: DeckChange| push(&client, decks(vec![change])).decks.pop().unwrap();
    let edit = || DeckChange {
        name: None,
        created_at: 99,
        ..deck(&id, "")
    };
    change(DeckChange {
        format: Some(Some("modern".into())),
        description: Some("Text".into()),
        banner_card_id: Some(Some(card.clone())),
        banner_position: Some(Some(250)),
        bracket: Some(Some(1)),
        ..deck(&id, "Name")
    });
    let row = change(DeckChange {
        name: Some("New".into()),
        ..edit()
    });
    assert_eq!(
        (
            row.name.as_str(),
            row.format.as_deref(),
            row.description.as_str(),
            row.banner_card_id.as_ref(),
            row.banner_position,
            row.bracket,
            row.created_at
        ),
        (
            "New",
            Some("modern"),
            "Text",
            Some(&card),
            Some(250),
            Some(1),
            1
        )
    );
    let row = change(DeckChange {
        format: Some(None),
        description: Some(String::new()),
        banner_card_id: Some(None),
        banner_position: Some(None),
        bracket: Some(None),
        ..edit()
    });
    assert_eq!(
        (
            row.name.as_str(),
            row.format,
            row.description.as_str(),
            row.banner_card_id,
            row.banner_position,
            row.bracket
        ),
        ("New", None, "", None, None, None)
    );

    // Slots are absolute, and stay as 0.
    push(&client, cards(&id, &card, 4));
    let page = push(&client, cards(&id, &card, 0));
    assert_eq!(page.deck_cards[0].quantity, 0);
    // So are a card's categories, in the order they came in, and stay as none.
    for names in [&["Ramp", "\"Élan\", \\ 'x'"][..], &["Draw"], &[]] {
        let page = push(&client, categorized(&id, &card, names));
        let [row] = page.deck_categories.as_slice() else {
            panic!("{page:?}");
        };
        assert_eq!((&row.deck_id, &row.oracle_id), (&id, &card));
        assert_eq!(row.categories, names);
    }

    let deleted = change(DeckChange {
        deleted: true,
        ..edit()
    });
    assert!(deleted.deleted);
    let before = pull(&client, 0);
    push(&client, decks(vec![deck(&id, "Back")]));
    push(&client, cards(&id, &card, 1));
    // Nor cards of a deck nobody made.
    push(&client, cards(&new_id(), &card, 1));
    push(&client, categorized(&id, &card, &["Ramp"]));
    push(&client, categorized(&new_id(), &card, &["Ramp"]));
    assert_eq!(pull(&client, 0), before);
    assert_eq!(client.account().unwrap().decks, 0);
}

#[test]
#[ignore = "needs Postgres: tools/test-server.sh"]
fn quantities_stay_in_range() {
    let server = Server::start();
    let (client, _) = server.sign_in("a@x.test");
    let card = new_id();
    // Nothing to take copies from: no row at all.
    let page = push(&client, collection(vec![copies(&card, -5)]));
    assert!(page.collection.is_empty());
    for (delta, quantity) in [
        (3, 3),
        (-5, 0),
        (2, 2),
        (MAX_QUANTITY, MAX_QUANTITY),
        (-1, MAX_QUANTITY - 1),
    ] {
        let page = push(&client, collection(vec![copies(&card, delta)]));
        assert_eq!(page.collection[0].quantity, quantity, "after {delta}");
    }
}

#[test]
#[ignore = "needs Postgres: tools/test-server.sh"]
fn users_do_not_meet() {
    let server = Server::start();
    let (ann, ann_account) = server.sign_in("ann@x.test");
    let (bob, bob_account) = server.sign_in("bob@x.test");
    assert_ne!(ann_account.id, bob_account.id);
    let (id, card) = (new_id(), new_id());
    push(&bob, decks(vec![deck(&id, "Bob's")]));
    push(&bob, cards(&id, &card, 4));
    push(&bob, collection(vec![copies(&card, 3)]));
    let bobs = pull(&bob, 0);

    // Ann sees nothing, and can't add to his deck.
    assert_eq!(rows_of(&pull(&ann, 0)), (0, 0));
    push(&ann, cards(&id, &card, 9));
    assert_eq!(rows_of(&pull(&ann, 0)), (0, 0));
    // The same ids are hers to use, and to delete.
    push(&ann, decks(vec![deck(&id, "Ann's")]));
    push(&ann, cards(&id, &card, 1));
    push(&ann, collection(vec![copies(&card, 1)]));
    let gone = DeckChange {
        deleted: true,
        ..deck(&id, "Ann's")
    };
    let anns = push(&ann, decks(vec![gone]));
    assert!(anns.decks[0].deleted);
    assert_eq!(anns.collection[0].quantity, 1);
    assert_eq!(pull(&bob, 0), bobs);

    // Nor his devices.
    let device = &bob.devices().unwrap()[0];
    let refused = ann.remove_device(&device.id).unwrap_err();
    assert_eq!(refused.code(), Some(ErrorCode::NotFound));
    assert_eq!(ann.devices().unwrap().len(), 1);
    // He can still change his own.
    let page = push(&bob, decks(vec![deck(&id, "Still Bob's")]));
    assert_eq!(page.decks[0].name, "Still Bob's");
}

#[test]
#[ignore = "needs Postgres: tools/test-server.sh"]
fn large_answers_are_compressed() {
    let server = Server::start();
    let (token, _) = server.sign_in_for_token("a@x.test");
    let client = Client::new(&server.url).unwrap().with_token(token.clone());
    let changes = (0..500).map(|_| copies(&new_id(), 1)).collect();
    push(&client, collection(changes));
    // ureq asks for gzip, unpacks it and drops the header that said so; the
    // length goes too.
    let plain = Call {
        token: Some(token),
        ..Call::post("/v1/sync", json!({ "cursor": 0 }))
    }
    .send(&server);
    assert_eq!(plain.status, 200);
    assert!(plain.headers.get("vary").is_some());
    let page: SyncResponse = serde_json::from_str(&plain.text).unwrap();
    assert_eq!(page.collection.len(), 500);
}

#[test]
#[ignore = "needs Postgres: tools/test-server.sh"]
fn everything_survives_a_restart() {
    let mut server = Server::start();
    let (token, _) = server.sign_in_for_token("a@x.test");
    let client = |server: &Server| Client::new(&server.url).unwrap().with_token(token.clone());
    let card = new_id();
    let request = SyncRequest {
        cursor: 0,
        batch: Some(batch(collection(vec![copies(&card, 2)]))),
        epoch: None,
    };
    let first = client(&server).sync(&request).unwrap();
    server.post("/v1/auth/code", json!({ "email": "b@x.test" }));
    let code = server.code("b@x.test");

    server.restart();
    // Still signed in, the batch is still known, and the code still works.
    assert_eq!(client(&server).sync(&request).unwrap(), first);
    let verify = json!({ "email": "b@x.test", "code": code, "device_name": "x" });
    assert_eq!(server.post("/v1/auth/verify", verify).status, 200);
}

#[test]
#[ignore = "needs Postgres: tools/test-server.sh"]
fn instances_can_start_together_on_an_empty_database() {
    let server = Server::start();
    server.execute("DROP SCHEMA public CASCADE; CREATE SCHEMA public");
    thread::scope(|s| {
        for _ in 0..5 {
            s.spawn(|| {
                server
                    .block_on(App::start(server.config()))
                    .map(drop)
                    .unwrap()
            });
        }
    });
    server.sign_in("a@x.test");
}
