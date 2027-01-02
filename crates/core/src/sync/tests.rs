use std::cell::RefCell;

use rusqlite::Connection;
use scrollrack_protocol::{
    Account, CollectionRow, DeckCardRow, DeckRow, MAX_BATCH_CHANGES, SyncRequest, SyncResponse,
    VerifyResponse,
};

use super::account::{self, CollectionChoice, Conflict};
use super::testkit::*;
use super::*;
use crate::bracket::Bracket;
use crate::collection::{self, Slot};
use crate::decks::{self, DeckUpdate, categories};
use crate::groups::{self, Kind};
use crate::model::{Board, Condition, Finish};

fn account(id: &str, copies: u64) -> Account {
    Account {
        id: id.into(),
        email: "someone@example.com".into(),
        decks: 0,
        collection_copies: copies,
    }
}

fn signed_in() -> Connection {
    let conn = device();
    link_device(&conn, &account("a", 0));
    conn
}

fn me(conn: &Connection) -> Identity {
    account::current(conn).unwrap().unwrap().identity()
}

fn owned(conn: &Connection) -> i64 {
    collection_of(conn).values().sum()
}

/// Records requests.
struct Spy<'a> {
    server: &'a MemoryServer,
    requests: RefCell<Vec<SyncRequest>>,
}

impl Transport for Spy<'_> {
    fn sync(&self, request: &SyncRequest) -> Result<SyncResponse, ApiError> {
        self.requests.borrow_mut().push(request.clone());
        self.server.sync(request)
    }
}

#[test]
fn devices_converge() {
    for seed in 0..600 {
        let page_rows = [1, 3, 5000][seed as usize % 3];
        let server = MemoryServer::with_page_rows(page_rows);
        let additive = seed % 2 == 0;
        check_convergence(
            &account("a", 0),
            &[&server, &server, &server],
            seed,
            60,
            additive,
        );
    }
}

#[test]
fn offline_additions_add_up_and_deck_counts_do_not() {
    let server = MemoryServer::default();
    let (a, b) = (signed_in(), signed_in());
    let deck = decks::create_deck(&a, "Burn", None).unwrap().id;
    sync(&a, &server).unwrap();
    sync(&b, &server).unwrap();

    collection::add(&a, &Slot::new(card_id(0)), 2).unwrap();
    collection::add(&b, &Slot::new(card_id(0)), 1).unwrap();
    for conn in [&a, &b] {
        decks::set_quantity(conn, &deck, &decks::Slot::new(Board::Main, card_id(0)), 4).unwrap();
    }
    for conn in [&a, &b, &a] {
        sync(conn, &server).unwrap();
    }
    for conn in [&a, &b] {
        assert_eq!(owned(conn), 3);
        let list = decks::deck(conn, &deck).unwrap().unwrap();
        assert_eq!(list.count(Board::Main), 4);
    }
}

#[test]
fn deck_fields_merge_one_by_one_and_deletion_wins() {
    let server = MemoryServer::default();
    let (a, b) = (signed_in(), signed_in());
    let deck = decks::create_deck(&a, "Burn", None).unwrap().id;
    sync(&a, &server).unwrap();
    sync(&b, &server).unwrap();

    let rename = DeckUpdate {
        name: Some("Fire".into()),
        ..Default::default()
    };
    let reformat = DeckUpdate {
        format: Some(Some("modern".into())),
        ..Default::default()
    };
    decks::update_deck(&a, &deck, &rename).unwrap();
    decks::update_deck(&b, &deck, &reformat).unwrap();
    for conn in [&a, &b, &a] {
        sync(conn, &server).unwrap();
    }
    for conn in [&a, &b] {
        let d = decks::deck(conn, &deck).unwrap().unwrap().deck;
        assert_eq!(
            (d.name.as_str(), d.format.as_deref()),
            ("Fire", Some("modern"))
        );
    }

    decks::delete_deck(&a, &deck).unwrap();
    decks::add_card(&b, &deck, &decks::Slot::new(Board::Main, card_id(0)), 1).unwrap();
    for conn in [&a, &b, &a] {
        sync(conn, &server).unwrap();
    }
    assert!(decks_of(&a).is_empty());
    assert!(decks_of(&b).is_empty());
}

#[test]
fn a_banner_keeps_its_own_position() {
    let banner = |card: Option<usize>, position| DeckUpdate {
        banner_card_id: card.map(|i| Some(card_id(i))),
        banner_position: position,
        ..Default::default()
    };
    // One moves the art while the other picks another, whoever is first.
    for order in [[0, 1, 0, 1], [1, 0, 1, 0]] {
        let server = MemoryServer::default();
        let devices = [signed_in(), signed_in()];
        let deck = decks::create_deck(&devices[0], "Burn", None).unwrap().id;
        decks::update_deck(&devices[0], &deck, &banner(Some(0), None)).unwrap();
        for conn in &devices {
            sync(conn, &server).unwrap();
        }
        decks::update_deck(&devices[0], &deck, &banner(None, Some(Some(500)))).unwrap();
        decks::update_deck(&devices[1], &deck, &banner(Some(1), None)).unwrap();
        for i in order {
            sync(&devices[i], &server).unwrap();
        }
        // The last to arrive.
        let want = match order[1] {
            0 => (Some(card_id(0)), Some(500)),
            _ => (Some(card_id(1)), None),
        };
        for conn in &devices {
            let d = decks::deck(conn, &deck).unwrap().unwrap().deck;
            assert_eq!((d.banner_card_id, d.banner_position), want);
        }
    }
}

#[test]
fn an_edit_during_a_round_keeps_its_banners_position() {
    let server = MemoryServer::default();
    let (a, b) = (signed_in(), signed_in());
    let deck = decks::create_deck(&a, "Burn", None).unwrap().id;
    sync(&a, &server).unwrap();
    sync(&b, &server).unwrap();
    let moved = DeckUpdate {
        banner_card_id: Some(Some(card_id(0))),
        banner_position: Some(Some(500)),
        ..Default::default()
    };
    decks::update_deck(&a, &deck, &moved).unwrap();
    sync(&a, &server).unwrap();

    // Picked after the round began, so it's merged before it's sent.
    let round = engine::begin(&b, &me(&b)).unwrap();
    let page = server
        .sync(&SyncRequest {
            cursor: round.cursor,
            epoch: round.epoch.clone(),
            batch: None,
        })
        .unwrap();
    let picked = DeckUpdate {
        banner_card_id: Some(Some(card_id(1))),
        ..Default::default()
    };
    decks::update_deck(&b, &deck, &picked).unwrap();
    engine::finish(&b, &round, &[page]).unwrap().unwrap();
    let d = decks::deck(&b, &deck).unwrap().unwrap().deck;
    assert_eq!(
        (d.banner_card_id, d.banner_position),
        (Some(card_id(1)), None)
    );
}

fn set_public(conn: &Connection, deck: &str, public: bool) {
    let update = DeckUpdate {
        public: Some(public),
        ..Default::default()
    };
    decks::update_deck(conn, deck, &update).unwrap();
}

fn is_public(conn: &Connection, deck: &str) -> bool {
    decks::deck(conn, deck).unwrap().unwrap().deck.public
}

#[test]
fn whether_a_deck_is_public_syncs_like_its_name() {
    let server = MemoryServer::default();
    let (a, b) = (signed_in(), signed_in());
    let deck = decks::create_deck(&a, "Burn", None).unwrap().id;
    sync(&a, &server).unwrap();
    sync(&b, &server).unwrap();
    assert!(!is_public(&b, &deck));

    set_public(&a, &deck, true);
    let round = engine::begin(&a, &me(&a)).unwrap();
    let change = &round.batch.as_ref().unwrap().changes.decks[0];
    assert_eq!((change.public, change.name.as_deref()), (Some(true), None));
    sync(&a, &server).unwrap();
    // A rename elsewhere meanwhile doesn't undo it.
    let update = DeckUpdate {
        name: Some("Red".into()),
        ..Default::default()
    };
    decks::update_deck(&b, &deck, &update).unwrap();
    for conn in [&b, &a] {
        sync(conn, &server).unwrap();
        assert!(is_public(conn, &deck));
        assert_eq!(decks::deck(conn, &deck).unwrap().unwrap().deck.name, "Red");
    }

    set_public(&b, &deck, false);
    sync(&b, &server).unwrap();
    sync(&a, &server).unwrap();
    assert!(!is_public(&a, &deck));
}

#[test]
fn the_bracket_picked_for_a_deck_syncs_like_its_name() {
    let server = MemoryServer::default();
    let (a, b) = (signed_in(), signed_in());
    let deck = decks::create_deck(&a, "Theme", Some("commander"))
        .unwrap()
        .id;
    let pick = |conn: &Connection, bracket| {
        let update = DeckUpdate {
            bracket: Some(bracket),
            ..Default::default()
        };
        decks::update_deck(conn, &deck, &update).unwrap();
    };
    let picked = |conn: &Connection| decks::deck(conn, &deck).unwrap().unwrap().deck.bracket;
    // With a new deck, and to another device.
    pick(&a, Some(Bracket::Exhibition));
    sync(&a, &server).unwrap();
    sync(&b, &server).unwrap();
    assert_eq!(picked(&b), Some(Bracket::Exhibition));

    pick(&a, Some(Bracket::Clash));
    let round = engine::begin(&a, &me(&a)).unwrap();
    let change = &round.batch.as_ref().unwrap().changes.decks[0];
    assert_eq!(
        (change.bracket, change.name.as_deref()),
        (Some(Some(3)), None)
    );
    sync(&a, &server).unwrap();
    // A rename elsewhere meanwhile doesn't undo it.
    let update = DeckUpdate {
        name: Some("Chairs".into()),
        ..Default::default()
    };
    decks::update_deck(&b, &deck, &update).unwrap();
    for conn in [&b, &a] {
        sync(conn, &server).unwrap();
        assert_eq!(picked(conn), Some(Bracket::Clash));
    }

    pick(&b, None);
    sync(&b, &server).unwrap();
    sync(&a, &server).unwrap();
    assert_eq!(picked(&a), None);
}

/// The categories of the card of `card_id(0)`, which the deck has to have.
fn categories_in(conn: &Connection, deck: &str) -> String {
    let list = decks::deck(conn, deck).unwrap().unwrap();
    let card = list.cards.iter().find(|c| c.card_id == card_id(0));
    card.unwrap().categories.join(", ")
}

/// A deck with `card_id(0)` and its Oracle id, on `conn`.
fn deck_of_one(conn: &Connection) -> (String, String) {
    let deck = decks::create_deck(conn, "Burn", None).unwrap().id;
    decks::add_card(conn, &deck, &decks::Slot::new(Board::Main, card_id(0)), 1).unwrap();
    let card = decks::deck(conn, &deck).unwrap().unwrap().cards.remove(0);
    (deck, card.oracle_id)
}

#[test]
fn the_last_edit_of_a_cards_categories_wins() {
    let server = MemoryServer::default();
    let (a, b) = (signed_in(), signed_in());
    let (deck, card) = deck_of_one(&a);
    let set = |conn: &Connection, names: &[&str]| {
        let names: Vec<String> = names.iter().map(|n| n.to_string()).collect();
        categories::set(conn, &deck, &card, &names).unwrap();
    };
    // With a new deck, and to another device.
    set(&a, &["Ramp", "Draw"]);
    sync(&a, &server).unwrap();
    assert!(sync(&b, &server).unwrap().decks_changed);
    assert_eq!(categories_in(&b, &deck), "Draw, Ramp");

    // Both change them: the one that gets there last stays, whole.
    set(&a, &["Ramp"]);
    set(&b, &["Draw", "Ramp", "Removal"]);
    for conn in [&a, &b, &a] {
        sync(conn, &server).unwrap();
    }
    for conn in [&a, &b] {
        assert_eq!(categories_in(conn, &deck), "Draw, Ramp, Removal");
    }

    categories::rename(&b, &deck, "Draw", "Cards").unwrap();
    categories::delete(&b, &deck, "Removal").unwrap();
    sync(&b, &server).unwrap();
    sync(&a, &server).unwrap();
    assert_eq!(categories_in(&a, &deck), "Cards, Ramp");
    set(&a, &[]);
    sync(&a, &server).unwrap();
    sync(&b, &server).unwrap();
    assert_eq!(categories_in(&b, &deck), "");
    assert!(!engine::has_local_changes(&a).unwrap());

    // None are left of a deck that's deleted.
    set(&a, &["Ramp"]);
    sync(&a, &server).unwrap();
    sync(&b, &server).unwrap();
    decks::delete_deck(&a, &deck).unwrap();
    sync(&a, &server).unwrap();
    sync(&b, &server).unwrap();
    for conn in [&a, &b] {
        let sql = "SELECT (SELECT count(*) FROM deck_categories)
                        + (SELECT count(*) FROM sync_deck_categories)";
        let left: i64 = conn.query_row(sql, [], |r| r.get(0)).unwrap();
        assert_eq!(left, 0);
        assert!(!engine::has_local_changes(conn).unwrap());
    }
}

/// An app from before there were categories: it skips them, and its cursor
/// moves on.
struct Older<'a>(&'a MemoryServer);

impl Transport for Older<'_> {
    fn sync(&self, request: &SyncRequest) -> Result<SyncResponse, ApiError> {
        let mut response = self.0.sync(request)?;
        response.deck_categories.clear();
        Ok(response)
    }
}

/// What updating the app does to the database of someone who synced:
/// `USER_SCHEMA_V14` in `crate::db`.
fn update_app(conn: &Connection) {
    conn.execute("UPDATE sync_state SET cursor = 0", [])
        .unwrap();
}

#[test]
fn what_an_older_app_skipped_arrives_after_the_update() {
    let server = MemoryServer::default();
    let (a, b) = (signed_in(), signed_in());
    let (deck, card) = deck_of_one(&a);
    categories::set(&a, &deck, &card, &["Ramp".into()]).unwrap();
    sync(&a, &server).unwrap();
    collection::add(&b, &Slot::new(card_id(1)), 2).unwrap();
    for _ in 0..2 {
        sync(&b, &Older(&server)).unwrap();
    }
    assert_eq!(categories_in(&b, &deck), "");

    // An edit that waits to be sent is kept.
    let slot = decks::Slot::new(Board::Main, card_id(0));
    decks::set_quantity(&b, &deck, &slot, 3).unwrap();
    update_app(&b);
    sync(&b, &server).unwrap();
    assert_eq!(categories_in(&b, &deck), "Ramp");
    assert_eq!(owned(&b), 2, "and nothing counts twice");
    sync(&a, &server).unwrap();
    let list = decks::deck(&a, &deck).unwrap().unwrap();
    assert_eq!(list.count(Board::Main), 3);
    assert_eq!(categories_in(&a, &deck), "Ramp");
}

#[test]
fn a_lost_answer_is_counted_once_after_the_update() {
    let server = MemoryServer::default();
    let b = signed_in();
    sync(&b, &server).unwrap();
    collection::add(&b, &Slot::new(card_id(0)), 3).unwrap();
    // The server has them, but the app is closed before it hears that.
    let round = engine::begin(&b, &me(&b)).unwrap();
    let ask = SyncRequest {
        cursor: round.cursor,
        batch: round.batch.clone(),
        epoch: round.epoch.clone(),
    };
    server.sync(&ask).unwrap();
    update_app(&b);
    collection::add(&b, &Slot::new(card_id(0)), 2).unwrap();
    for _ in 0..2 {
        sync(&b, &server).unwrap();
    }
    assert_eq!(owned(&b), 5);
    let other = signed_in();
    sync(&other, &server).unwrap();
    assert_eq!(owned(&other), 5);
}

#[test]
fn a_public_deck_is_private_in_another_account() {
    let device = signed_in();
    let deck = decks::create_deck(&device, "Burn", None).unwrap().id;
    set_public(&device, &deck, true);
    let first = MemoryServer::default();
    sync(&device, &first).unwrap();

    // Signing out and back in changes nothing.
    account::unlink(&device).unwrap();
    link_device(&device, &account("a", 0));
    assert!(is_public(&device, &deck));

    account::unlink(&device).unwrap();
    link_device(&device, &account("b", 0));
    assert!(!is_public(&device, &deck));
    let round = engine::begin(&device, &me(&device)).unwrap();
    let second = MemoryServer::default();
    assert!(round.batch.is_none(), "the first round only asks");
    sync(&device, &second).unwrap();
    let other = device_of("b");
    sync(&other, &second).unwrap();
    assert!(!is_public(&other, &deck));

    // Back in the first account, where it still is public.
    account::unlink(&device).unwrap();
    link_device(&device, &account("a", 0));
    sync(&device, &first).unwrap();
    assert!(is_public(&device, &deck));
}

fn device_of(id: &str) -> Connection {
    let conn = device();
    link_device(&conn, &account(id, 0));
    conn
}

#[test]
fn groups_follow_the_account_and_its_collection() {
    let server = MemoryServer::default();
    let (a, b) = (signed_in(), signed_in());
    let slot = Slot::new(card_id(0));
    collection::add(&a, &slot, 3).unwrap();
    let binder = groups::create(&a, "Binder", Kind::Owned).unwrap().id;
    let wish = groups::create(&a, "Wishlist", Kind::Wanted).unwrap().id;
    groups::add(&a, &binder, &slot, 3).unwrap();
    groups::add(&a, &wish, &slot, 1).unwrap();
    sync(&a, &server).unwrap();
    assert!(sync(&b, &server).unwrap().collection_changed);
    assert_eq!(groups_of(&a), groups_of(&b));

    // Sold offline on both: 2 copies in all, which neither knows.
    groups::rename(&a, &binder, "Trades").unwrap();
    for conn in [&a, &b] {
        collection::add(conn, &slot, -1).unwrap();
    }
    for conn in [&a, &b, &a] {
        sync(conn, &server).unwrap();
    }
    for conn in [&a, &b] {
        assert_eq!(owned(conn), 1);
        assert_eq!(groups::stats(conn, &binder).unwrap().copies, 1);
        assert_eq!(groups::stats(conn, &wish).unwrap().copies, 1);
        assert!(!engine::has_local_changes(conn).unwrap());
        let name = groups::group(conn, &binder).unwrap().unwrap().name;
        assert_eq!(name, "Trades");
    }

    // Deleting wins over edits made meanwhile.
    groups::delete(&a, &wish).unwrap();
    groups::add(&b, &wish, &slot, 5).unwrap();
    groups::rename(&b, &wish, "Wants").unwrap();
    for conn in [&a, &b, &a] {
        sync(conn, &server).unwrap();
    }
    assert_eq!(groups_of(&a).len(), 1);
    assert_eq!(groups_of(&a), groups_of(&b));
}

#[test]
fn outcome_says_what_to_reload() {
    let server = MemoryServer::default();
    let (a, b) = (signed_in(), signed_in());
    collection::add(&a, &Slot::new(card_id(0)), 2).unwrap();
    let sent = sync(&a, &server).unwrap();
    assert_eq!(sent.sent, 1);
    assert!(!sent.collection_changed, "our own change coming back");
    let got = sync(&b, &server).unwrap();
    assert!(got.collection_changed && !got.decks_changed);
    let idle = sync(&b, &server).unwrap();
    assert_eq!(idle, Outcome::default());
}

#[test]
fn a_moved_entry_leaves_its_old_slot_everywhere() {
    let server = MemoryServer::default();
    let (a, b) = (signed_in(), signed_in());
    let slot = Slot::new(card_id(0));
    collection::add(&a, &slot, 2).unwrap();
    sync(&a, &server).unwrap();
    let entry = &collection::entries_for_card(
        &a,
        &a.query_row(
            "SELECT oracle_id FROM cards WHERE id = ?1",
            [card_id(0)],
            |r| r.get::<_, String>(0),
        )
        .unwrap(),
    )
    .unwrap()[0];
    let foil = Slot {
        finish: Finish::Foil,
        condition: Condition::LightlyPlayed,
        ..slot
    };
    collection::update_entry(&a, &entry.id, &foil).unwrap();
    sync(&a, &server).unwrap();
    sync(&b, &server).unwrap();
    assert_eq!(collection_of(&a), collection_of(&b));
    assert_eq!(collection_of(&b).len(), 1);
}

#[test]
fn large_uploads_go_in_batches_without_orphaned_cards() {
    let server = MemoryServer::default();
    let (a, b) = (device(), signed_in());
    // More decks than fit one batch by count, and enough text to split the
    // batches by size too.
    let text = "x".repeat(4_000);
    let n = MAX_BATCH_CHANGES + 100;
    let tx = a.unchecked_transaction().unwrap();
    for i in 0..n {
        let id = crate::ids::new_id();
        tx.execute(
            "INSERT INTO decks (id, name, description, created_at, updated_at)
             VALUES (?1, ?2, ?3, 1, 1)",
            rusqlite::params![id, format!("Deck {i}"), text],
        )
        .unwrap();
        tx.execute(
            "INSERT INTO deck_cards (id, deck_id, board, card_id, oracle_id, quantity,
                                     created_at, updated_at)
             VALUES (?1, ?2, 'main', ?3, ?3, 1, 1, 1)",
            rusqlite::params![crate::ids::new_id(), id, card_id(0)],
        )
        .unwrap();
    }
    tx.commit().unwrap();
    link_device(&a, &account("a", 0));
    let spy = Spy {
        server: &server,
        requests: RefCell::default(),
    };
    let outcome = sync(&a, &spy).unwrap();
    assert_eq!(outcome.sent, 2 * n);
    for r in spy.requests.borrow().iter() {
        let size = serde_json::to_vec(r).unwrap().len();
        assert!(size < scrollrack_protocol::MAX_BODY_BYTES / 2, "{size}");
    }
    sync(&b, &server).unwrap();
    assert_eq!(decks_of(&a), decks_of(&b));
    assert_eq!(decks_of(&b).len(), n);
}

#[test]
fn local_data_the_server_would_refuse_does_not_block_the_rest() {
    let server = MemoryServer::default();
    let a = signed_in();
    let name = format!("a\0{}", "é".repeat(scrollrack_protocol::MAX_DECK_NAME * 2));
    decks::create_deck(&a, &name, None).unwrap();
    a.execute_batch(
        "INSERT INTO collection_cards (id, card_id, oracle_id, finish, condition, lang,
                                       quantity, created_at, updated_at)
         VALUES ('x', 'not-a-uuid', 'o', 'nonfoil', 'nm', 'en', 1, 1, 1)",
    )
    .unwrap();
    collection::set_quantity(&a, &Slot::new(card_id(1)), u32::MAX).unwrap();
    sync(&a, &server).unwrap();
    sync(&a, &server).unwrap();
    assert!(!engine::has_local_changes(&a).unwrap());
    assert_eq!(
        decks::list_decks(&a).unwrap()[0].deck.name,
        name,
        "kept here"
    );
    let b = signed_in();
    sync(&b, &server).unwrap();
    assert_eq!(owned(&b), scrollrack_protocol::MAX_QUANTITY);
    assert_eq!(decks_of(&b).len(), 1);
}

#[test]
fn a_full_account_takes_removals_and_refuses_growth() {
    let server = MemoryServer::with_collection_limit(3);
    let conn = signed_in();
    sync(&conn, &server).unwrap();
    let slot = |i| Slot::new(card_id(i));
    for i in 0..5 {
        collection::add(&conn, &slot(i), 1).unwrap();
    }
    let refused = sync(&conn, &server).unwrap_err();
    assert!(
        matches!(&refused, Error::Api(e) if e.code() == Some(ErrorCode::AccountFull)),
        "{refused}"
    );
    // Not kept for sending again: the next round works it out anew.
    let outbox: i64 = conn
        .query_row("SELECT count(*) FROM sync_outbox", [], |r| r.get(0))
        .unwrap();
    assert_eq!(outbox, 0);
    assert!(sync(&conn, &server).is_err());

    for i in 0..3 {
        collection::set_quantity(&conn, &slot(i), 0).unwrap();
    }
    sync(&conn, &server).unwrap();
    let other = signed_in();
    sync(&other, &server).unwrap();
    assert_eq!(collection_of(&other), collection_of(&conn));
    assert_eq!(owned(&other), 2);
}

/// Devices that synced after the backup was made, one with an edit it hadn't
/// sent yet; then the server goes back to the backup.
///
/// What the backup has wins, as restoring is how damage is undone; what it
/// doesn't know at all comes back from the devices, and edits not yet sent
/// are kept.
fn restore_from_backup(new_epoch: bool) {
    let server = MemoryServer::default();
    let (a, b) = (signed_in(), signed_in());
    collection::add(&a, &Slot::new(card_id(0)), 1).unwrap();
    sync(&a, &server).unwrap();
    sync(&b, &server).unwrap();
    let backup = server.snapshot();

    collection::add(&a, &Slot::new(card_id(1)), 2).unwrap();
    collection::add(&a, &Slot::new(card_id(0)), 4).unwrap();
    let deck = decks::create_deck(&a, "Made after the backup", None)
        .unwrap()
        .id;
    decks::set_quantity(&a, &deck, &decks::Slot::new(Board::Main, card_id(2)), 3).unwrap();
    let binder = groups::create(&a, "Binder", Kind::Owned).unwrap().id;
    groups::add(&a, &binder, &Slot::new(card_id(1)), 2).unwrap();
    sync(&a, &server).unwrap();
    sync(&b, &server).unwrap();
    // Only on a.
    collection::add(&a, &Slot::new(card_id(3)), 1).unwrap();

    server.restore(&backup, new_epoch);
    // b comes back first, so what it re-sends is on the server when a does.
    collection::add(&b, &Slot::new(card_id(4)), 1).unwrap();
    for conn in [&b, &a, &b] {
        sync(conn, &server).unwrap();
    }

    // Card 0 had 1 copy in the backup.
    let want: Vec<(String, i64)> = [(0, 1), (1, 2), (3, 1), (4, 1)]
        .into_iter()
        .map(|(card, copies)| (card_id(card), copies))
        .collect();
    let by_card = |conn: &Connection| -> Vec<(String, i64)> {
        let mut cards: Vec<_> = (collection_of(conn).into_iter())
            .map(|([card, ..], copies)| (card, copies))
            .collect();
        cards.sort();
        cards
    };
    let other = signed_in();
    sync(&other, &server).unwrap();
    for conn in [&a, &b, &other] {
        assert_eq!(by_card(conn), want);
        let list = decks::deck(conn, &deck)
            .unwrap()
            .expect("the deck came back");
        assert_eq!(list.count(Board::Main), 3);
        assert_eq!(groups::stats(conn, &binder).unwrap().copies, 2);
    }
}

#[test]
fn a_restored_server_gets_back_what_devices_have() {
    restore_from_backup(true);
}

#[test]
fn a_restore_is_noticed_without_a_new_epoch() {
    restore_from_backup(false);
}

#[test]
fn an_answer_for_another_round_is_dropped() {
    let server = MemoryServer::default();
    let a = signed_in();
    sync(&a, &server).unwrap();
    collection::add(&a, &Slot::new(card_id(0)), 2).unwrap();
    // Two processes start with the same batch; both get an answer.
    let round = engine::begin(&a, &me(&a)).unwrap();
    let again = engine::begin(&a, &me(&a)).unwrap();
    assert_eq!(round, again);
    let ask = SyncRequest {
        cursor: round.cursor,
        batch: round.batch.clone(),
        epoch: round.epoch.clone(),
    };
    let (first, second) = (server.sync(&ask).unwrap(), server.sync(&ask).unwrap());
    assert!(engine::finish(&a, &round, &[first]).unwrap().is_some());
    assert!(engine::finish(&a, &again, &[second]).unwrap().is_none());
    assert_eq!(owned(&a), 2);

    // Signed out while a request was under way.
    let round = engine::begin(&a, &me(&a)).unwrap();
    account::unlink(&a).unwrap();
    assert!(matches!(
        engine::finish(&a, &round, &[]),
        Err(Error::SignedOut)
    ));
}

/// Runs `during` on the first request, after the server has answered it:
/// another process doing something meanwhile.
struct Meanwhile<'a, T, F: FnOnce()> {
    server: &'a T,
    during: RefCell<Option<F>>,
    answer: Option<ErrorCode>,
}

impl<'a, T, F: FnOnce()> Meanwhile<'a, T, F> {
    fn new(server: &'a T, during: F) -> Self {
        Meanwhile {
            server,
            during: RefCell::new(Some(during)),
            answer: None,
        }
    }
}

impl<T: Transport, F: FnOnce()> Transport for Meanwhile<'_, T, F> {
    fn sync(&self, request: &SyncRequest) -> Result<SyncResponse, ApiError> {
        let response = self.server.sync(request);
        if let Some(during) = self.during.borrow_mut().take() {
            during();
            if let Some(code) = self.answer {
                return Err(ApiError::Server(scrollrack_protocol::ErrorBody {
                    code,
                    message: String::new(),
                }));
            }
        }
        response
    }
}

/// Sign `conn` into another account, with its own token.
fn sign_into_b(conn: &Connection) {
    account::link(
        conn,
        &account("b", 0),
        "https://test.invalid",
        "key-b",
        CollectionChoice::Combine,
    )
    .unwrap();
}

/// Refuses every request.
struct Refuse(ErrorCode);

impl Transport for Refuse {
    fn sync(&self, _: &SyncRequest) -> Result<SyncResponse, ApiError> {
        Err(ApiError::Server(scrollrack_protocol::ErrorBody {
            code: self.0,
            message: String::new(),
        }))
    }
}

/// Two connections to one user database in a new folder, as two processes
/// would have. The folder is the first; remove it when done.
fn shared_db() -> (std::path::PathBuf, Connection, Connection) {
    let dir = std::env::temp_dir().join(format!("scrollrack-shared-{}", crate::ids::new_id()));
    std::fs::create_dir_all(&dir).unwrap();
    let (catalog, user) = (dir.join("cards.sqlite"), dir.join("user.sqlite"));
    add_test_cards(&crate::db::open(&catalog).unwrap());
    let open = || crate::db::open_user(&user, &catalog).unwrap();
    (dir.clone(), open(), open())
}

#[test]
fn a_sync_has_the_database_to_itself() {
    let server = MemoryServer::default();
    let (dir, one, two) = shared_db();
    link_device(&one, &account("a", 0));
    sync(&one, &server).unwrap();
    collection::add(&one, &Slot::new(card_id(0)), 1).unwrap();

    // While `one`'s batch is on its way (and taken), `two` tries the same
    // batch and is told the account is full. Were it to drop the batch,
    // `one` couldn't finish, and would send the copy again.
    let during = RefCell::new(None);
    let busy = Meanwhile::new(&server, || {
        *during.borrow_mut() = Some(sync(&two, &Refuse(ErrorCode::AccountFull)));
    });
    sync(&one, &busy).unwrap();
    let during = during.into_inner().unwrap();
    assert!(matches!(during, Err(Error::Busy)), "{during:?}");

    let other = signed_in();
    sync(&other, &server).unwrap();
    assert_eq!(owned(&other), 1, "sent twice");
    // And it's let go of.
    sync(&two, &server).unwrap();
    // A database in memory has none to wait for.
    let memory = signed_in();
    let _held = lock(&memory).unwrap();
    sync(&memory, &server).unwrap();
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn signing_in_returns_its_own_link() {
    /// Signs the database into b after the first change that signs it in.
    struct Relinking<'a> {
        conn: &'a Connection,
        done: std::cell::Cell<bool>,
    }
    impl Db for Relinking<'_> {
        fn with<R>(&self, f: impl FnOnce(&Connection) -> R) -> R {
            let result = f(self.conn);
            if !self.done.get() && account::current(self.conn).unwrap().is_some() {
                self.done.set(true);
                sign_into_b(self.conn);
            }
            result
        }
    }
    let dir = std::env::temp_dir().join(format!("scrollrack-sign-in-{}", crate::ids::new_id()));
    std::fs::create_dir_all(&dir).unwrap();
    let tokens = TokenStore::Files(dir.clone());
    let conn = device();
    let db = Relinking {
        conn: &conn,
        done: Default::default(),
    };
    let verified = VerifyResponse {
        token: "token-a".into(),
        account: account("a", 0),
    };
    let client = Client::new("https://test.invalid").unwrap();
    let (link, _) = sign_in(&db, &tokens, &client, &verified, CollectionChoice::Combine).unwrap();
    assert_eq!(account::current(&conn).unwrap().unwrap().account_id, "b");
    // What's done with the token must be for a, not b.
    assert_eq!(link.account_id, "a");
    let token = tokens.load(&link.token_key).unwrap();
    assert_eq!(token.as_deref(), Some("token-a"));
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn signing_in_twice_at_once_keeps_token_and_account_together() {
    // `one` signs back into a (which resumes), and `two` into b at some
    // point while `one` does: at each in turn, until `one` is over first.
    for at in 1.. {
        let server = MemoryServer::default();
        let (dir, one, two) = shared_db();
        link_device(&one, &account("a", 0));
        sync(&one, &server).unwrap();
        account::unlink(&one).unwrap();
        // Refused at once while `one` is writing, rather than waiting.
        two.busy_timeout(std::time::Duration::ZERO).unwrap();

        let two = std::sync::Arc::new(Mutex::new(Some(two)));
        let mut steps = 0;
        one.progress_handler(1, {
            let two = two.clone();
            Some(move || {
                steps += 1;
                if steps == at
                    && let Some(two) = two.lock().unwrap().take()
                {
                    let _ = account::link(
                        &two,
                        &account("b", 0),
                        "https://test.invalid",
                        "key-b",
                        CollectionChoice::Combine,
                    );
                }
                false
            })
        });
        let (link, _) = account::link(
            &one,
            &account("a", 0),
            "https://test.invalid",
            "key-a2",
            CollectionChoice::Combine,
        )
        .unwrap();
        one.progress_handler(0, None::<fn() -> bool>);
        // Whichever came last, the token is its account's.
        let now = account::current(&one).unwrap().unwrap();
        let pair = (now.account_id.as_str(), now.token_key.as_str());
        assert!(
            pair == ("a", "key-a2") || pair == ("b", "key-b"),
            "at {at}: {pair:?}"
        );
        assert_eq!(
            (link.account_id.as_str(), link.token_key.as_str()),
            ("a", "key-a2"),
            "at {at}"
        );
        let over = two.lock().unwrap().is_some();
        std::fs::remove_dir_all(&dir).unwrap();
        if over {
            break;
        }
    }
}

#[test]
fn a_local_edit_survives_its_row_on_two_pages() {
    let server = MemoryServer::default();
    let a = signed_in();
    let deck = decks::create_deck(&a, "Burn", None).unwrap().id;
    decks::set_quantity(&a, &deck, &decks::Slot::new(Board::Main, card_id(0)), 2).unwrap();
    sync(&a, &server).unwrap();
    sync(&a, &server).unwrap();

    // Edited here while an answer is on its way that has the deck and the
    // slot twice: first as edited here, then changed again elsewhere.
    let round = engine::begin(&a, &me(&a)).unwrap();
    let rename = DeckUpdate {
        name: Some("Mine".into()),
        ..Default::default()
    };
    decks::update_deck(&a, &deck, &rename).unwrap();
    decks::set_quantity(&a, &deck, &decks::Slot::new(Board::Main, card_id(0)), 3).unwrap();
    let page = server
        .sync(&SyncRequest {
            cursor: 0,
            batch: None,
            epoch: None,
        })
        .unwrap();
    let (deck_row, slot_row) = (page.decks[0].clone(), page.deck_cards[0].clone());
    let pages = [
        SyncResponse {
            cursor: round.cursor + 1,
            more: true,
            decks: vec![DeckRow {
                name: "Mine".into(),
                ..deck_row.clone()
            }],
            deck_cards: vec![DeckCardRow {
                quantity: 3,
                ..slot_row.clone()
            }],
            ..page.clone()
        },
        SyncResponse {
            cursor: round.cursor + 2,
            more: false,
            decks: vec![DeckRow {
                name: "Theirs".into(),
                ..deck_row
            }],
            deck_cards: vec![DeckCardRow {
                quantity: 4,
                ..slot_row
            }],
            ..page
        },
    ];
    let merged = engine::finish(&a, &round, &pages).unwrap().unwrap();
    assert_eq!(merged.received, 4);
    let list = decks::deck(&a, &deck).unwrap().unwrap();
    assert_eq!(list.deck.name, "Mine");
    assert_eq!(list.count(Board::Main), 3);
    // Sent next, as any local edit.
    assert!(engine::has_local_changes(&a).unwrap());
}

#[test]
fn coming_back_from_another_account_takes_the_newer_slot() {
    let (one, two) = (MemoryServer::default(), MemoryServer::default());
    let (a, b) = (signed_in(), signed_in());
    let deck = decks::create_deck(&a, "Burn", None).unwrap().id;
    decks::set_quantity(&a, &deck, &decks::Slot::new(Board::Main, card_id(0)), 4).unwrap();
    sync(&a, &one).unwrap();
    sync(&a, &one).unwrap();
    sync(&b, &one).unwrap();
    link_device(&a, &account("other", 0));
    sync(&a, &two).unwrap();
    decks::set_quantity(&b, &deck, &decks::Slot::new(Board::Main, card_id(0)), 2).unwrap();
    sync(&b, &one).unwrap();

    link_device(&a, &account("a", 0));
    sync(&a, &one).unwrap();
    sync(&a, &one).unwrap();
    sync(&b, &one).unwrap();
    for conn in [&a, &b] {
        let list = decks::deck(conn, &deck).unwrap().unwrap();
        assert_eq!(list.count(Board::Main), 2);
    }
}

#[test]
fn an_edit_during_the_first_sync_after_coming_back_stays() {
    let (one, two) = (MemoryServer::default(), MemoryServer::default());
    let (a, b) = (signed_in(), signed_in());
    let deck = decks::create_deck(&a, "Burn", None).unwrap().id;
    decks::set_quantity(&a, &deck, &decks::Slot::new(Board::Main, card_id(0)), 4).unwrap();
    sync(&a, &one).unwrap();
    sync(&a, &one).unwrap();
    sync(&b, &one).unwrap();
    link_device(&a, &account("other", 0));
    sync(&a, &two).unwrap();

    // Back on the first account: the first round's request is out when the
    // deck is edited here. What was here before is stale, but this edit is
    // new and must stay, and be sent.
    link_device(&a, &account("a", 0));
    let editing = Meanwhile::new(&one, || {
        decks::set_quantity(&a, &deck, &decks::Slot::new(Board::Main, card_id(0)), 3).unwrap();
        let rename = decks::DeckUpdate {
            name: Some("Burn 2".into()),
            ..Default::default()
        };
        decks::update_deck(&a, &deck, &rename).unwrap();
    });
    sync(&a, &editing).unwrap();
    sync(&a, &one).unwrap();
    sync(&b, &one).unwrap();
    for conn in [&a, &b] {
        let list = decks::deck(conn, &deck).unwrap().unwrap();
        assert_eq!(
            (list.deck.name.as_str(), list.count(Board::Main)),
            ("Burn 2", 3)
        );
    }
}

#[test]
fn signing_into_another_account_meanwhile_stops_the_sync() {
    let server = MemoryServer::default();
    let (a, other) = (signed_in(), signed_in());
    decks::create_deck(&other, "Only in a", None).unwrap();
    sync(&other, &server).unwrap();

    // The answer is a's, but by then the database is b's: none of it may be
    // merged, and no round may start for b with a's token.
    let spy = Spy {
        server: &server,
        requests: RefCell::default(),
    };
    let relinking = Meanwhile::new(&spy, || sign_into_b(&a));
    let result = sync(&a, &relinking);
    assert!(matches!(result, Err(Error::AccountChanged)), "{result:?}");
    assert_eq!(spy.requests.borrow().len(), 1);
    assert!(decks_of(&a).is_empty(), "a's deck merged into b");
    let link = account::current(&a).unwrap().unwrap();
    assert_eq!((link.account_id.as_str(), link.last_synced_at), ("b", None));

    // Nor can a round of a's be begun, finished, reconciled or dropped.
    let b = me(&a);
    let a_again = Identity {
        account_id: "a".into(),
        token_key: "key".into(),
    };
    assert!(matches!(
        engine::begin(&a, &a_again),
        Err(Error::AccountChanged)
    ));
    let round = engine::begin(&a, &b).unwrap();
    // Signed in again to the same account, with a new token.
    account::link(
        &a,
        &account("b", 0),
        "https://test.invalid",
        "key-b2",
        CollectionChoice::Combine,
    )
    .unwrap();
    for result in [
        engine::finish(&a, &round, &[]).map(drop),
        engine::reconcile(&a, &round, &[]).map(drop),
        engine::drop_batch(&a, &round),
    ] {
        assert!(matches!(result, Err(Error::AccountChanged)), "{result:?}");
    }
}

#[test]
fn a_late_unauthorized_signs_out_only_its_own_sign_in() {
    let dir = std::env::temp_dir().join(format!("scrollrack-forget-{}", crate::ids::new_id()));
    std::fs::create_dir_all(&dir).unwrap();
    let tokens = TokenStore::Files(dir.clone());
    let server = MemoryServer::default();
    let conn = signed_in();
    tokens.save("key", "token-a").unwrap();
    let a = me(&conn);

    // a's token is refused, but b signed in before the answer came.
    let mut relinking = Meanwhile::new(&server, || {
        tokens.save("key-b", "token-b").unwrap();
        sign_into_b(&conn);
    });
    relinking.answer = Some(ErrorCode::Unauthorized);
    let result = sync_signed_in(&conn, &tokens, &a, &relinking);
    assert!(
        matches!(&result, Err(Error::Api(e)) if e.code() == Some(ErrorCode::Unauthorized)),
        "{result:?}"
    );
    let link = account::current(&conn)
        .unwrap()
        .expect("b is still signed in");
    assert_eq!(
        (link.account_id.as_str(), link.token_key.as_str()),
        ("b", "key-b")
    );
    assert_eq!(tokens.load("key-b").unwrap().as_deref(), Some("token-b"));
    assert_eq!(tokens.load("key").unwrap(), None, "a's token is of no use");

    // Without anyone else, it does sign out.
    forget(&conn, &tokens, &me(&conn)).unwrap();
    assert_eq!(account::current(&conn).unwrap(), None);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_stale_reconcile_does_not_undo_a_newer_round() {
    let server = MemoryServer::default();
    let (a, other) = (signed_in(), signed_in());
    collection::add(&a, &Slot::new(card_id(0)), 1).unwrap();
    sync(&a, &server).unwrap();
    let backup = server.snapshot();
    collection::add(&a, &Slot::new(card_id(1)), 2).unwrap();
    sync(&a, &server).unwrap();
    server.restore(&backup, true);

    // One process finds out about the restore and asks for everything...
    let round = engine::begin(&a, &me(&a)).unwrap();
    let ask = SyncRequest {
        cursor: round.cursor,
        batch: round.batch.clone(),
        epoch: round.epoch.clone(),
    };
    let refused = server.sync(&ask).unwrap_err();
    assert_eq!(refused.code(), Some(ErrorCode::Resync));
    let from_start = server
        .sync(&SyncRequest {
            cursor: 0,
            batch: None,
            epoch: None,
        })
        .unwrap();
    let pages = all_pages(&server, from_start).unwrap();
    // ...while another reconciles and sends card 1 again.
    sync(&a, &server).unwrap();
    assert!(engine::reconcile(&a, &round, &pages).unwrap().is_none());

    sync(&a, &server).unwrap();
    sync(&other, &server).unwrap();
    assert_eq!(owned(&a), 3);
    assert_eq!(owned(&other), 3, "card 1 sent twice");
}

#[test]
fn a_slot_on_two_pages_is_merged_once() {
    let server = MemoryServer::default();
    let a = signed_in();
    sync(&a, &server).unwrap();
    collection::add(&a, &Slot::new(card_id(0)), 10).unwrap();
    sync(&a, &server).unwrap();

    // Removed here while an answer with the slot on two pages is on its way:
    // 5 copies on the first, then 10 again on the second.
    let round = engine::begin(&a, &me(&a)).unwrap();
    collection::set_quantity(&a, &Slot::new(card_id(0)), 0).unwrap();
    let mut page = server
        .sync(&SyncRequest {
            cursor: 0,
            batch: None,
            epoch: None,
        })
        .unwrap();
    let row = page.collection[0].clone();
    assert_eq!(row.quantity, 10);
    page.collection = vec![CollectionRow {
        quantity: 5,
        ..row.clone()
    }];
    let pages = [
        SyncResponse {
            cursor: round.cursor + 1,
            more: true,
            ..page.clone()
        },
        SyncResponse {
            cursor: round.cursor + 2,
            more: false,
            collection: vec![row],
            ..page
        },
    ];
    let merged = engine::finish(&a, &round, &pages).unwrap().unwrap();
    assert_eq!(merged.received, 2);
    assert_eq!(owned(&a), 0, "the removal stays");
}

#[test]
fn signing_back_in_resumes() {
    let server = MemoryServer::default();
    let a = signed_in();
    collection::add(&a, &Slot::new(card_id(0)), 2).unwrap();
    sync(&a, &server).unwrap();
    account::unlink(&a).unwrap();
    assert!(matches!(sync(&a, &server), Err(Error::SignedOut)));
    collection::add(&a, &Slot::new(card_id(0)), 1).unwrap();

    assert_eq!(account::needs_choice(&a, &account("a", 2)).unwrap(), None);
    link_device(&a, &account("a", 2));
    sync(&a, &server).unwrap();
    assert_eq!(owned(&a), 3, "not 5");
}

#[test]
fn first_sign_in_asks_only_when_both_sides_have_cards() {
    let a = device();
    assert_eq!(account::needs_choice(&a, &account("a", 9)).unwrap(), None);
    collection::add(&a, &Slot::new(card_id(0)), 2).unwrap();
    assert_eq!(account::needs_choice(&a, &account("a", 0)).unwrap(), None);
    assert_eq!(
        account::needs_choice(&a, &account("a", 9)).unwrap(),
        Some(Conflict {
            local_copies: 2,
            account_copies: 9
        })
    );
}

#[test]
fn collection_choice_on_first_sign_in() {
    for (choice, expected) in [
        (CollectionChoice::Combine, 5),
        (CollectionChoice::UseAccount, 3),
    ] {
        let server = MemoryServer::default();
        let (a, b) = (signed_in(), device());
        collection::add(&a, &Slot::new(card_id(0)), 3).unwrap();
        sync(&a, &server).unwrap();
        collection::add(&b, &Slot::new(card_id(0)), 2).unwrap();
        decks::create_deck(&b, "Mine", None).unwrap();
        account::link(&b, &account("a", 3), "https://x.invalid", "k", choice).unwrap();
        sync(&b, &server).unwrap();
        sync(&a, &server).unwrap();
        assert_eq!(owned(&a), expected);
        assert_eq!(owned(&b), expected);
        assert_eq!(decks_of(&a).len(), 1, "decks are always kept");
    }
}

#[test]
fn coming_back_from_another_account_keeps_the_newer_deck() {
    let (one, two) = (MemoryServer::default(), MemoryServer::default());
    let (a, b) = (signed_in(), signed_in());
    let deck = decks::create_deck(&a, "Old", None).unwrap().id;
    sync(&a, &one).unwrap();
    sync(&b, &one).unwrap();
    link_device(&a, &account("other", 0));
    sync(&a, &two).unwrap();
    let rename = DeckUpdate {
        name: Some("New".into()),
        ..Default::default()
    };
    decks::update_deck(&b, &deck, &rename).unwrap();
    sync(&b, &one).unwrap();
    link_device(&a, &account("a", 0));
    sync(&a, &one).unwrap();
    assert_eq!(decks::deck(&a, &deck).unwrap().unwrap().deck.name, "New");
}

#[test]
fn backs_up_before_the_first_sign_in_only() {
    let dir = std::env::temp_dir().join(format!("scrollrack-sync-{}", crate::ids::new_id()));
    std::fs::create_dir_all(&dir).unwrap();
    let (catalog, user) = (dir.join("cards.sqlite"), dir.join("user.sqlite"));
    crate::db::open(&catalog).unwrap();
    let conn = crate::db::open_user(&user, &catalog).unwrap();
    let link = |id| {
        account::link(
            &conn,
            &account(id, 0),
            "https://x.invalid",
            "k",
            CollectionChoice::Combine,
        )
        .unwrap()
        .1
    };
    assert_eq!(link("a"), None, "nothing to back up");
    decks::create_deck(&conn, "Burn", None).unwrap();
    let copy = link("b").expect("a backup");
    let copied: String = Connection::open(&copy)
        .unwrap()
        .query_row("SELECT name FROM decks", [], |r| r.get(0))
        .unwrap();
    assert_eq!(copied, "Burn");
    sync(&conn, &MemoryServer::default()).unwrap();
    assert_eq!(link("b"), None, "resumes");
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn token_files_are_private() {
    let dir = std::env::temp_dir().join(format!("scrollrack-token-{}", crate::ids::new_id()));
    std::fs::create_dir_all(&dir).unwrap();
    let store = TokenStore::Files(dir.clone());
    assert_eq!(store.load("k").unwrap(), None);
    store.save("k", "one").unwrap();
    store.save("k", "two").unwrap();
    assert_eq!(store.load("k").unwrap().as_deref(), Some("two"));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = std::fs::metadata(dir.join("token-k"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }
    store.delete("k").unwrap();
    store.delete("k").unwrap();
    assert_eq!(store.load("k").unwrap(), None);
    std::fs::remove_dir_all(&dir).unwrap();
}

/// Going over to the keychain doesn't sign anyone out.
#[test]
fn a_token_file_is_found_by_a_keychain_build() {
    let dir = std::env::temp_dir().join(format!("scrollrack-token-{}", crate::ids::new_id()));
    std::fs::create_dir_all(&dir).unwrap();
    TokenStore::Files(dir.clone()).save("k", "kept").unwrap();
    let store = TokenStore::Keychain(dir.clone());
    assert_eq!(store.load("k").unwrap().as_deref(), Some("kept"));
    std::fs::remove_dir_all(&dir).unwrap();
}

/// Uses the real keychain, so only on request:
/// `cargo test -p scrollrack-core keychain -- --ignored`.
#[test]
#[ignore = "touches the system keychain"]
fn keychain_round_trip() {
    let key = token::new_key();
    let store = TokenStore::Keychain(std::env::temp_dir());
    store.save(&key, "secret").unwrap();
    let loaded = store.load(&key);
    store.delete(&key).unwrap();
    assert_eq!(loaded.unwrap().as_deref(), Some("secret"));
    assert_eq!(store.load(&key).unwrap(), None);
}

#[test]
fn protocol_keys_match_the_model() {
    assert_eq!(
        scrollrack_protocol::GROUP_KINDS,
        Kind::ALL.map(Kind::as_str)
    );
    use scrollrack_protocol::{BOARDS, CONDITIONS, FINISHES};
    assert_eq!(BOARDS, Board::ALL.map(Board::as_str));
    assert_eq!(FINISHES, Finish::ALL.map(Finish::as_str));
    assert_eq!(CONDITIONS, Condition::ALL.map(Condition::as_str));
}
