use std::cell::RefCell;

use mooligan_protocol::{Account, MAX_BATCH_CHANGES, SyncRequest, SyncResponse};
use rusqlite::Connection;

use super::account::{self, CollectionChoice, Conflict};
use super::testkit::*;
use super::*;
use crate::collection::{self, Slot};
use crate::decks::{self, DeckUpdate};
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
        decks::set_quantity(conn, &deck, Board::Main, &card_id(0), 4).unwrap();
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
    decks::add_card(&b, &deck, Board::Main, &card_id(0), 1).unwrap();
    for conn in [&a, &b, &a] {
        sync(conn, &server).unwrap();
    }
    assert!(decks_of(&a).is_empty());
    assert!(decks_of(&b).is_empty());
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
        assert!(size < mooligan_protocol::MAX_BODY_BYTES / 2, "{size}");
    }
    sync(&b, &server).unwrap();
    assert_eq!(decks_of(&a), decks_of(&b));
    assert_eq!(decks_of(&b).len(), n);
}

#[test]
fn local_data_the_server_would_refuse_does_not_block_the_rest() {
    let server = MemoryServer::default();
    let a = signed_in();
    let name = format!("a\0{}", "é".repeat(mooligan_protocol::MAX_DECK_NAME * 2));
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
    assert_eq!(owned(&b), mooligan_protocol::MAX_QUANTITY);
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
    decks::set_quantity(&a, &deck, Board::Main, &card_id(2), 3).unwrap();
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
    let round = engine::begin(&a).unwrap();
    let again = engine::begin(&a).unwrap();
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
    let round = engine::begin(&a).unwrap();
    account::unlink(&a).unwrap();
    assert!(matches!(
        engine::finish(&a, &round, &[]),
        Err(Error::SignedOut)
    ));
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
    let dir = std::env::temp_dir().join(format!("mooligan-sync-{}", crate::ids::new_id()));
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
    let dir = std::env::temp_dir().join(format!("mooligan-token-{}", crate::ids::new_id()));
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

/// Uses the real keychain, so only on request:
/// `cargo test -p mooligan-core keychain -- --ignored`.
#[test]
#[ignore = "touches the system keychain"]
fn keychain_round_trip() {
    let key = token::new_key();
    let store = TokenStore::Keychain;
    store.save(&key, "secret").unwrap();
    let loaded = store.load(&key);
    store.delete(&key).unwrap();
    assert_eq!(loaded.unwrap().as_deref(), Some("secret"));
    assert_eq!(store.load(&key).unwrap(), None);
}

#[test]
fn protocol_keys_match_the_model() {
    use mooligan_protocol::{BOARDS, CONDITIONS, FINISHES};
    assert_eq!(BOARDS, Board::ALL.map(Board::as_str));
    assert_eq!(FINISHES, Finish::ALL.map(Finish::as_str));
    assert_eq!(CONDITIONS, Condition::ALL.map(Condition::as_str));
}
