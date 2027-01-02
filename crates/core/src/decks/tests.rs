use rusqlite::{Connection, params};

use super::*;
use crate::db;
use crate::model::color::{G, R, U};

/// One catalog printing for user-data tests; other columns keep their
/// defaults (an English, default, paper printing).
pub(crate) struct Print<'a> {
    pub id: &'a str,
    pub oracle_id: Option<&'a str>,
    pub name: &'a str,
    pub set: &'a str,
    pub number: &'a str,
    pub released: &'a str,
    pub type_line: &'a str,
    pub cmc: f64,
    pub colors: u8,
    pub usd: Option<f64>,
    pub usd_foil: Option<f64>,
    pub eur: Option<f64>,
}

pub(crate) fn insert_print(conn: &Connection, p: &Print) {
    conn.execute(
        "INSERT INTO cards (id, oracle_id, name, name_folded, lang, layout, set_code, set_name,
                            collector_number, rarity, released_at, type_line, cmc, colors,
                            color_identity, usd, usd_foil, eur)
         VALUES (?1, ?2, ?3, ?4, 'en', 'normal', ?5, upper(?5), ?6, 'common', ?7, ?8, ?9,
                 ?10, ?10, ?11, ?12, ?13)",
        params![
            p.id,
            p.oracle_id,
            p.name,
            text::fold(p.name),
            p.set,
            p.number,
            p.released,
            p.type_line,
            p.cmc,
            p.colors,
            p.usd,
            p.usd_foil,
            p.eur
        ],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO card_images (card_id, normal, art_crop) VALUES (?1, ?1 || '/normal', ?1 || '/art')",
        [p.id],
    )
    .unwrap();
}

/// A user database with a small catalog:
///
/// | id | card | set |
/// |---|---|---|
/// | `bolt-m10`, `bolt-2xm` | Lightning Bolt (R instant) | m10 2009, 2xm 2020 |
/// | `guide` | Goblin Guide (R creature) | zen |
/// | `krenko` | Krenko, Mob Boss (R legendary) | ddt |
/// | `cs` | Counterspell (U instant) | mh2 |
/// | `elf` | Llanowar Elves (G creature) | m19 |
/// | `mountain` | Mountain (basic land) | m10 |
/// | `nooracle` | Oracle-less card (`oracle_id` NULL) | rvr |
pub(crate) fn catalog() -> Connection {
    let conn = db::open_user_in_memory().unwrap();
    let base = Print {
        id: "",
        oracle_id: None,
        name: "",
        set: "",
        number: "1",
        released: "2020-01-01",
        type_line: "",
        cmc: 0.0,
        colors: 0,
        usd: None,
        usd_foil: None,
        eur: None,
    };
    for p in [
        Print {
            id: "bolt-m10",
            oracle_id: Some("o-bolt"),
            name: "Lightning Bolt",
            set: "m10",
            number: "146",
            released: "2009-07-17",
            type_line: "Instant",
            cmc: 1.0,
            colors: R,
            usd: Some(2.0),
            usd_foil: Some(20.0),
            eur: Some(1.5),
        },
        Print {
            id: "bolt-2xm",
            oracle_id: Some("o-bolt"),
            name: "Lightning Bolt",
            set: "2xm",
            number: "129",
            released: "2020-08-07",
            type_line: "Instant",
            cmc: 1.0,
            colors: R,
            usd: Some(1.0),
            usd_foil: Some(5.0),
            eur: Some(0.8),
        },
        Print {
            id: "guide",
            oracle_id: Some("o-guide"),
            name: "Goblin Guide",
            set: "zen",
            number: "126",
            released: "2009-10-02",
            type_line: "Creature — Goblin Scout",
            cmc: 1.0,
            colors: R,
            usd: Some(3.0),
            ..base
        },
        Print {
            id: "krenko",
            oracle_id: Some("o-krenko"),
            name: "Krenko, Mob Boss",
            set: "ddt",
            number: "52",
            released: "2017-11-10",
            type_line: "Legendary Creature — Goblin Warrior",
            cmc: 4.0,
            colors: R,
            ..base
        },
        Print {
            id: "cs",
            oracle_id: Some("o-cs"),
            name: "Counterspell",
            set: "mh2",
            number: "267",
            released: "2021-06-18",
            type_line: "Instant",
            cmc: 2.0,
            colors: U,
            usd: Some(1.0),
            ..base
        },
        Print {
            id: "elf",
            oracle_id: Some("o-elf"),
            name: "Llanowar Elves",
            set: "m19",
            number: "314",
            released: "2018-07-13",
            type_line: "Creature — Elf Druid",
            cmc: 1.0,
            colors: G,
            ..base
        },
        Print {
            id: "mountain",
            oracle_id: Some("o-mountain"),
            name: "Mountain",
            set: "m10",
            number: "242",
            released: "2009-07-17",
            type_line: "Basic Land — Mountain",
            ..base
        },
        Print {
            id: "nooracle",
            name: "Oracleless",
            set: "rvr",
            type_line: "Instant",
            ..base
        },
    ] {
        insert_print(&conn, &p);
    }
    conn
}

/// `(board, card_id, quantity)` of a deck, in deck order.
fn slots(conn: &Connection, id: &str) -> Vec<(Board, String, u32)> {
    deck(conn, id)
        .unwrap()
        .unwrap()
        .cards
        .into_iter()
        .map(|c| (c.board, c.card_id, c.quantity))
        .collect()
}

fn slot(board: Board, card: &str, n: u32) -> (Board, String, u32) {
    (board, card.to_string(), n)
}

/// Every row of a deck's cards, deleted ones too: `(board, card_id,
/// quantity, deleted)`.
fn raw_rows(conn: &Connection, deck_id: &str) -> Vec<(String, String, u32, bool)> {
    conn.prepare(
        "SELECT board, card_id, quantity, deleted_at IS NOT NULL FROM deck_cards
         WHERE deck_id = ?1 ORDER BY board, card_id",
    )
    .unwrap()
    .query_map([deck_id], |r| {
        Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
    })
    .unwrap()
    .collect::<Result<_, _>>()
    .unwrap()
}

fn updated_at(conn: &Connection, deck_id: &str) -> i64 {
    conn.query_row(
        "SELECT updated_at FROM decks WHERE id = ?1",
        [deck_id],
        |r| r.get(0),
    )
    .unwrap()
}

// ---------------------------------------------------------------------------
// Decks

#[test]
fn create_and_load_empty_deck() {
    let conn = catalog();
    let d = create_deck(&conn, "Burn", Some(" Modern ")).unwrap();
    assert_eq!(d.name, "Burn");
    assert_eq!(d.format.as_deref(), Some("modern"));
    assert_eq!(d.description, "");
    assert_eq!(d.created_at, d.updated_at);
    assert_eq!(d.id.len(), 36);
    let list = deck(&conn, &d.id).unwrap().unwrap();
    assert_eq!(list.deck, d);
    assert!(list.cards.is_empty());
    assert_eq!(list.count(Board::Main), 0);

    let no_format = create_deck(&conn, "Pile", None).unwrap();
    assert_eq!(no_format.format, None);
    assert_eq!(deck(&conn, "nope").unwrap(), None);
}

#[test]
fn unknown_format_is_rejected() {
    let conn = catalog();
    assert!(matches!(
        create_deck(&conn, "X", Some("highlander")),
        Err(Error::UnknownFormat(f)) if f == "highlander"
    ));
    assert!(list_decks(&conn).unwrap().is_empty());
    let d = create_deck(&conn, "X", None).unwrap();
    let update = DeckUpdate {
        format: Some(Some("nope".into())),
        ..Default::default()
    };
    assert!(matches!(
        update_deck(&conn, &d.id, &update),
        Err(Error::UnknownFormat(_))
    ));
    assert_eq!(deck(&conn, &d.id).unwrap().unwrap().deck, d);
}

#[test]
fn update_deck_fields() {
    let conn = catalog();
    let d = create_deck(&conn, "Old", Some("modern")).unwrap();
    let u = update_deck(
        &conn,
        &d.id,
        &DeckUpdate {
            name: Some("New".into()),
            description: Some("Goes fast".into()),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(u.name, "New");
    assert_eq!(u.description, "Goes fast");
    assert_eq!(u.format.as_deref(), Some("modern"), "None leaves it alone");
    assert!(u.updated_at > d.updated_at);
    assert_eq!(u.created_at, d.created_at);
    assert_eq!(deck(&conn, &d.id).unwrap().unwrap().deck, u);

    let cleared = update_deck(
        &conn,
        &d.id,
        &DeckUpdate {
            format: Some(None),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(cleared.format, None);
    assert_eq!(cleared.name, "New");
    let set = update_deck(
        &conn,
        &d.id,
        &DeckUpdate {
            format: Some(Some("PAUPER".into())),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(set.format.as_deref(), Some("pauper"));
    assert!(matches!(
        update_deck(&conn, "nope", &DeckUpdate::default()),
        Err(Error::NotFound(id)) if id == "nope"
    ));
}

#[test]
fn delete_deck_is_soft() {
    let conn = catalog();
    let d = create_deck(&conn, "Burn", None).unwrap();
    add_card(&conn, &d.id, &Slot::new(Board::Main, "bolt-m10"), 4).unwrap();
    delete_deck(&conn, &d.id).unwrap();

    assert_eq!(deck(&conn, &d.id).unwrap(), None);
    assert!(list_decks(&conn).unwrap().is_empty());
    // Rows stay, marked deleted.
    let deleted: (bool, i64) = conn
        .query_row(
            "SELECT deleted_at IS NOT NULL, updated_at FROM decks WHERE id = ?1",
            [&d.id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert!(deleted.0);
    assert!(deleted.1 > d.updated_at);
    assert_eq!(
        raw_rows(&conn, &d.id),
        [("main".into(), "bolt-m10".into(), 4, true)]
    );

    for result in [
        delete_deck(&conn, &d.id).map(|_| ()),
        add_card(&conn, &d.id, &Slot::new(Board::Main, "bolt-m10"), 1).map(|_| ()),
        set_quantity(&conn, &d.id, &Slot::new(Board::Main, "bolt-m10"), 1),
        move_card(
            &conn,
            &d.id,
            &Slot::new(Board::Main, "bolt-m10"),
            Board::Sideboard,
            1,
        ),
        set_printing(
            &conn,
            &d.id,
            &Slot::new(Board::Main, "bolt-m10"),
            "bolt-2xm",
        ),
        duplicate_deck(&conn, &d.id, "Copy").map(|_| ()),
        update_deck(&conn, &d.id, &DeckUpdate::default()).map(|_| ()),
        check_legality(&conn, &d.id).map(|_| ()),
        owned_counts(&conn, &d.id).map(|_| ()),
    ] {
        assert!(matches!(result, Err(Error::NotFound(_))), "{result:?}");
    }
}

#[test]
fn a_bracket_is_picked_until_it_is_not() {
    let conn = catalog();
    let id = create_deck(&conn, "Theme", Some("commander")).unwrap().id;
    let pick = |bracket| {
        let update = DeckUpdate {
            bracket,
            ..Default::default()
        };
        let updated = update_deck(&conn, &id, &update).unwrap();
        assert_eq!(deck(&conn, &id).unwrap().unwrap().deck, updated);
        updated.bracket
    };
    assert_eq!(pick(None), None);
    assert_eq!(
        pick(Some(Some(Bracket::Exhibition))),
        Some(Bracket::Exhibition)
    );
    assert_eq!(pick(None), Some(Bracket::Exhibition), "left alone");
    assert_eq!(pick(Some(None)), None);
}

#[test]
fn duplicate_copies_live_cards() {
    let conn = catalog();
    let d = create_deck(&conn, "Burn", Some("modern")).unwrap();
    update_deck(
        &conn,
        &d.id,
        &DeckUpdate {
            description: Some("desc".into()),
            banner_card_id: Some(Some("cs".into())),
            banner_position: Some(Some(400)),
            bracket: Some(Some(Bracket::Exhibition)),
            public: Some(true),
            ..Default::default()
        },
    )
    .unwrap();
    add_card(&conn, &d.id, &Slot::new(Board::Main, "bolt-m10"), 4).unwrap();
    add_card(&conn, &d.id, &Slot::new(Board::Sideboard, "cs"), 2).unwrap();
    add_card(&conn, &d.id, &Slot::new(Board::Main, "guide"), 1).unwrap();
    add_card(&conn, &d.id, &Slot::new(Board::Main, "guide"), -1).unwrap();

    let copy = duplicate_deck(&conn, &d.id, "Burn v2").unwrap();
    assert_ne!(copy.id, d.id);
    assert_eq!(copy.name, "Burn v2");
    assert_eq!(copy.format.as_deref(), Some("modern"));
    assert_eq!(copy.description, "desc");
    assert_eq!(copy.banner_card_id.as_deref(), Some("cs"));
    assert_eq!(copy.banner_position, Some(400));
    assert_eq!(copy.bracket, Some(Bracket::Exhibition));
    assert!(!copy.public, "nobody asked for that");
    assert_eq!(slots(&conn, &copy.id), slots(&conn, &d.id));
    // Only live slots, with fresh row ids.
    assert_eq!(raw_rows(&conn, &copy.id).len(), 2);
    let ids = |id: &str| -> Vec<String> {
        deck(&conn, id)
            .unwrap()
            .unwrap()
            .cards
            .into_iter()
            .map(|c| c.id)
            .collect()
    };
    assert!(ids(&copy.id).iter().all(|i| !ids(&d.id).contains(i)));

    // Independent afterwards.
    add_card(&conn, &copy.id, &Slot::new(Board::Main, "bolt-m10"), -4).unwrap();
    assert_eq!(deck(&conn, &d.id).unwrap().unwrap().count(Board::Main), 4);
}

// ---------------------------------------------------------------------------
// Slots

#[test]
fn add_card_adds_removes_and_revives() {
    let conn = catalog();
    let d = create_deck(&conn, "Burn", None).unwrap();
    assert_eq!(
        add_card(&conn, &d.id, &Slot::new(Board::Main, "bolt-m10"), 3).unwrap(),
        3
    );
    assert_eq!(
        add_card(&conn, &d.id, &Slot::new(Board::Main, "bolt-m10"), 1).unwrap(),
        4
    );
    assert_eq!(
        add_card(&conn, &d.id, &Slot::new(Board::Main, "bolt-m10"), -1).unwrap(),
        3
    );
    let row_id = deck(&conn, &d.id).unwrap().unwrap().cards[0].id.clone();

    // Never below zero; zero soft-deletes.
    assert_eq!(
        add_card(&conn, &d.id, &Slot::new(Board::Main, "bolt-m10"), -10).unwrap(),
        0
    );
    assert!(slots(&conn, &d.id).is_empty());
    assert_eq!(
        raw_rows(&conn, &d.id),
        [("main".into(), "bolt-m10".into(), 3, true)]
    );
    // Removing from an empty slot is a no-op.
    assert_eq!(
        add_card(&conn, &d.id, &Slot::new(Board::Main, "bolt-m10"), -1).unwrap(),
        0
    );

    // Re-adding revives the same row.
    assert_eq!(
        add_card(&conn, &d.id, &Slot::new(Board::Main, "bolt-m10"), 2).unwrap(),
        2
    );
    let list = deck(&conn, &d.id).unwrap().unwrap();
    assert_eq!(list.cards[0].id, row_id);
    assert_eq!(list.cards[0].quantity, 2);
    assert_eq!(raw_rows(&conn, &d.id).len(), 1);

    // Same printing on another board is another slot.
    add_card(&conn, &d.id, &Slot::new(Board::Sideboard, "bolt-m10"), 1).unwrap();
    assert_eq!(
        slots(&conn, &d.id),
        [
            slot(Board::Main, "bolt-m10", 2),
            slot(Board::Sideboard, "bolt-m10", 1)
        ]
    );
}

#[test]
fn add_card_validates() {
    let conn = catalog();
    let d = create_deck(&conn, "Burn", None).unwrap();
    assert!(matches!(
        add_card(&conn, &d.id, &Slot::new(Board::Main, "nope"), 1),
        Err(Error::UnknownCard(id)) if id == "nope"
    ));
    assert!(matches!(
        set_quantity(&conn, &d.id, &Slot::new(Board::Main, "nope"), 1),
        Err(Error::UnknownCard(_))
    ));
    assert!(matches!(
        add_card(&conn, "nope", &Slot::new(Board::Main, "bolt-m10"), 1),
        Err(Error::NotFound(_))
    ));
    assert!(raw_rows(&conn, &d.id).is_empty());
}

#[test]
fn stores_oracle_id_or_card_id() {
    let conn = catalog();
    let d = create_deck(&conn, "X", None).unwrap();
    add_card(&conn, &d.id, &Slot::new(Board::Main, "bolt-2xm"), 1).unwrap();
    add_card(&conn, &d.id, &Slot::new(Board::Main, "nooracle"), 1).unwrap();
    let cards = deck(&conn, &d.id).unwrap().unwrap().cards;
    let oracle = |id: &str| {
        cards
            .iter()
            .find(|c| c.card_id == id)
            .unwrap()
            .oracle_id
            .clone()
    };
    assert_eq!(oracle("bolt-2xm"), "o-bolt");
    assert_eq!(oracle("nooracle"), "nooracle");
}

#[test]
fn card_changes_bump_the_deck() {
    let conn = catalog();
    let d = create_deck(&conn, "Burn", None).unwrap();
    let mut last = updated_at(&conn, &d.id);
    let mut check = |what: &str, changed: bool| {
        let now = updated_at(&conn, &d.id);
        if changed {
            assert!(now > last, "{what} bumps updated_at");
        } else {
            assert_eq!(now, last, "{what} doesn't bump updated_at");
        }
        last = now;
    };
    add_card(&conn, &d.id, &Slot::new(Board::Main, "bolt-m10"), 4).unwrap();
    check("add", true);
    set_quantity(&conn, &d.id, &Slot::new(Board::Main, "bolt-m10"), 4).unwrap();
    check("same quantity", false);
    set_quantity(&conn, &d.id, &Slot::new(Board::Main, "bolt-m10"), 3).unwrap();
    check("set", true);
    move_card(
        &conn,
        &d.id,
        &Slot::new(Board::Main, "bolt-m10"),
        Board::Sideboard,
        1,
    )
    .unwrap();
    check("move", true);
    set_printing(
        &conn,
        &d.id,
        &Slot::new(Board::Main, "bolt-m10"),
        "bolt-2xm",
    )
    .unwrap();
    check("set printing", true);
    set_quantity(&conn, &d.id, &Slot::new(Board::Main, "bolt-2xm"), 0).unwrap();
    check("remove", true);
    set_quantity(&conn, &d.id, &Slot::new(Board::Main, "bolt-2xm"), 0).unwrap();
    check("remove again", false);
}

#[test]
fn slot_rows_carry_timestamps() {
    let conn = catalog();
    let d = create_deck(&conn, "Burn", None).unwrap();
    add_card(&conn, &d.id, &Slot::new(Board::Main, "bolt-m10"), 1).unwrap();
    let read = || -> (i64, i64) {
        conn.query_row(
            "SELECT created_at, updated_at FROM deck_cards WHERE deck_id = ?1",
            [&d.id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap()
    };
    let (created, updated) = read();
    assert_eq!(created, updated);
    assert!(created >= d.created_at);
    add_card(&conn, &d.id, &Slot::new(Board::Main, "bolt-m10"), 1).unwrap();
    let (created2, updated2) = read();
    assert_eq!(created2, created);
    assert!(updated2 > updated, "updated_at strictly grows");
}

#[test]
fn set_quantity_sets_and_deletes() {
    let conn = catalog();
    let d = create_deck(&conn, "Burn", None).unwrap();
    set_quantity(&conn, &d.id, &Slot::new(Board::Main, "guide"), 3).unwrap();
    set_quantity(&conn, &d.id, &Slot::new(Board::Main, "guide"), 1).unwrap();
    assert_eq!(slots(&conn, &d.id), [slot(Board::Main, "guide", 1)]);
    set_quantity(&conn, &d.id, &Slot::new(Board::Main, "guide"), 0).unwrap();
    assert!(slots(&conn, &d.id).is_empty());
    set_quantity(&conn, &d.id, &Slot::new(Board::Main, "guide"), 0).unwrap();
    set_quantity(&conn, &d.id, &Slot::new(Board::Main, "guide"), 2).unwrap();
    assert_eq!(slots(&conn, &d.id), [slot(Board::Main, "guide", 2)]);
    assert_eq!(raw_rows(&conn, &d.id).len(), 1);
}

#[test]
fn move_card_between_boards() {
    let conn = catalog();
    let d = create_deck(&conn, "Burn", None).unwrap();
    add_card(&conn, &d.id, &Slot::new(Board::Main, "bolt-m10"), 4).unwrap();
    move_card(
        &conn,
        &d.id,
        &Slot::new(Board::Main, "bolt-m10"),
        Board::Sideboard,
        1,
    )
    .unwrap();
    assert_eq!(
        slots(&conn, &d.id),
        [
            slot(Board::Main, "bolt-m10", 3),
            slot(Board::Sideboard, "bolt-m10", 1)
        ]
    );
    // Merges into the target; moves at most what's there.
    move_card(
        &conn,
        &d.id,
        &Slot::new(Board::Main, "bolt-m10"),
        Board::Sideboard,
        10,
    )
    .unwrap();
    assert_eq!(slots(&conn, &d.id), [slot(Board::Sideboard, "bolt-m10", 4)]);
    // Back, reviving the main slot's row.
    move_card(
        &conn,
        &d.id,
        &Slot::new(Board::Sideboard, "bolt-m10"),
        Board::Main,
        2,
    )
    .unwrap();
    assert_eq!(
        slots(&conn, &d.id),
        [
            slot(Board::Main, "bolt-m10", 2),
            slot(Board::Sideboard, "bolt-m10", 2)
        ]
    );
    assert_eq!(raw_rows(&conn, &d.id).len(), 2);

    // No-ops.
    let before = slots(&conn, &d.id);
    move_card(
        &conn,
        &d.id,
        &Slot::new(Board::Main, "bolt-m10"),
        Board::Main,
        1,
    )
    .unwrap();
    move_card(
        &conn,
        &d.id,
        &Slot::new(Board::Main, "bolt-m10"),
        Board::Maybe,
        0,
    )
    .unwrap();
    move_card(
        &conn,
        &d.id,
        &Slot::new(Board::Main, "guide"),
        Board::Maybe,
        1,
    )
    .unwrap();
    move_card(
        &conn,
        &d.id,
        &Slot::new(Board::Main, "nope"),
        Board::Maybe,
        1,
    )
    .unwrap();
    assert_eq!(slots(&conn, &d.id), before);
}

#[test]
fn set_printing_swaps_and_merges() {
    let conn = catalog();
    let d = create_deck(&conn, "Burn", None).unwrap();
    add_card(&conn, &d.id, &Slot::new(Board::Main, "bolt-m10"), 3).unwrap();
    set_printing(
        &conn,
        &d.id,
        &Slot::new(Board::Main, "bolt-m10"),
        "bolt-2xm",
    )
    .unwrap();
    assert_eq!(slots(&conn, &d.id), [slot(Board::Main, "bolt-2xm", 3)]);

    add_card(&conn, &d.id, &Slot::new(Board::Main, "bolt-m10"), 1).unwrap();
    set_printing(
        &conn,
        &d.id,
        &Slot::new(Board::Main, "bolt-m10"),
        "bolt-2xm",
    )
    .unwrap();
    assert_eq!(slots(&conn, &d.id), [slot(Board::Main, "bolt-2xm", 4)]);

    // Only that board.
    add_card(&conn, &d.id, &Slot::new(Board::Sideboard, "bolt-2xm"), 1).unwrap();
    set_printing(
        &conn,
        &d.id,
        &Slot::new(Board::Sideboard, "bolt-2xm"),
        "bolt-m10",
    )
    .unwrap();
    assert_eq!(
        slots(&conn, &d.id),
        [
            slot(Board::Main, "bolt-2xm", 4),
            slot(Board::Sideboard, "bolt-m10", 1)
        ]
    );
}

#[test]
fn set_printing_validates() {
    let conn = catalog();
    let d = create_deck(&conn, "Burn", None).unwrap();
    add_card(&conn, &d.id, &Slot::new(Board::Main, "bolt-m10"), 3).unwrap();
    assert!(matches!(
        set_printing(&conn, &d.id, &Slot::new(Board::Main, "bolt-m10"), "cs"),
        Err(Error::DifferentCard(id)) if id == "cs"
    ));
    assert!(matches!(
        set_printing(&conn, &d.id, &Slot::new(Board::Main, "bolt-m10"), "nope"),
        Err(Error::UnknownCard(id)) if id == "nope"
    ));
    // Empty slot or same printing: nothing to do.
    set_printing(
        &conn,
        &d.id,
        &Slot::new(Board::Sideboard, "bolt-m10"),
        "bolt-2xm",
    )
    .unwrap();
    set_printing(
        &conn,
        &d.id,
        &Slot::new(Board::Main, "bolt-m10"),
        "bolt-m10",
    )
    .unwrap();
    assert_eq!(slots(&conn, &d.id), [slot(Board::Main, "bolt-m10", 3)]);
    assert_eq!(raw_rows(&conn, &d.id).len(), 1);
}

// ---------------------------------------------------------------------------
// Reading

#[test]
fn deck_orders_by_board_then_name_with_card_data() {
    let conn = catalog();
    let d = create_deck(&conn, "Krenko", Some("commander")).unwrap();
    add_card(&conn, &d.id, &Slot::new(Board::Maybe, "elf"), 1).unwrap();
    add_card(&conn, &d.id, &Slot::new(Board::Sideboard, "cs"), 1).unwrap();
    add_card(&conn, &d.id, &Slot::new(Board::Main, "mountain"), 30).unwrap();
    add_card(&conn, &d.id, &Slot::new(Board::Main, "bolt-m10"), 1).unwrap();
    add_card(&conn, &d.id, &Slot::new(Board::Main, "guide"), 1).unwrap();
    add_card(&conn, &d.id, &Slot::new(Board::Commander, "krenko"), 1).unwrap();
    let list = deck(&conn, &d.id).unwrap().unwrap();
    let order: Vec<(Board, &str)> = list
        .cards
        .iter()
        .map(|c| (c.board, c.card.as_ref().unwrap().name.as_str()))
        .collect();
    assert_eq!(
        order,
        [
            (Board::Commander, "Krenko, Mob Boss"),
            (Board::Main, "Goblin Guide"),
            (Board::Main, "Lightning Bolt"),
            (Board::Main, "Mountain"),
            (Board::Sideboard, "Counterspell"),
            (Board::Maybe, "Llanowar Elves"),
        ]
    );
    assert_eq!(list.count(Board::Main), 32);
    assert_eq!(list.count(Board::Commander), 1);

    let krenko = &list.cards[0];
    assert_eq!(krenko.card_id, "krenko");
    assert_eq!(krenko.oracle_id, "o-krenko");
    assert_eq!(krenko.cmc, 4.0);
    assert_eq!(krenko.colors, R);
    assert_eq!(krenko.color_identity, R);
    let card = krenko.card.as_ref().unwrap();
    assert_eq!(card.id, "krenko");
    assert_eq!(card.set_code, "ddt");
    assert_eq!(card.image_normal.as_deref(), Some("krenko/normal"));
}

#[test]
fn deck_falls_back_to_default_printing() {
    let conn = catalog();
    let d = create_deck(&conn, "X", None).unwrap();
    // Slots whose printings have left the catalog (written by an older
    // catalog): one whose card is still there, one gone entirely.
    for (card, oracle) in [("old-bolt", "o-bolt"), ("gone", "o-gone")] {
        conn.execute(
            "INSERT INTO deck_cards (id, deck_id, board, card_id, oracle_id, quantity,
                                     created_at, updated_at)
             VALUES (?1, ?2, 'main', ?1, ?3, 2, 1, 1)",
            params![card, d.id, oracle],
        )
        .unwrap();
    }
    let list = deck(&conn, &d.id).unwrap().unwrap();
    assert_eq!(list.cards.len(), 2);
    let bolt = &list.cards[0];
    assert_eq!(bolt.card_id, "old-bolt", "the stored id is kept");
    let shown = bolt.card.as_ref().unwrap();
    assert_eq!(shown.name, "Lightning Bolt");
    assert!(["bolt-m10", "bolt-2xm"].contains(&shown.id.as_str()));
    assert_eq!((bolt.cmc, bolt.colors, bolt.color_identity), (1.0, R, R));

    let gone = &list.cards[1];
    assert_eq!(gone.card_id, "gone");
    assert_eq!(gone.card, None);
    assert_eq!((gone.cmc, gone.colors, gone.color_identity), (0.0, 0, 0));

    // Copies of a missing printing can still be changed and removed.
    assert_eq!(
        add_card(&conn, &d.id, &Slot::new(Board::Main, "gone"), 1).unwrap(),
        3
    );
    set_quantity(&conn, &d.id, &Slot::new(Board::Main, "gone"), 0).unwrap();
    assert_eq!(deck(&conn, &d.id).unwrap().unwrap().cards.len(), 1);
    // But not re-added once removed.
    assert!(matches!(
        add_card(&conn, &d.id, &Slot::new(Board::Main, "gone"), 1),
        Err(Error::UnknownCard(_))
    ));
}

#[test]
fn deck_skips_unknown_boards() {
    let conn = catalog();
    let d = create_deck(&conn, "X", None).unwrap();
    add_card(&conn, &d.id, &Slot::new(Board::Main, "guide"), 1).unwrap();
    conn.execute(
        "INSERT INTO deck_cards (id, deck_id, board, card_id, oracle_id, quantity,
                                 created_at, updated_at)
         VALUES ('future', ?1, 'attractions', 'bolt-m10', 'o-bolt', 1, 1, 1)",
        [&d.id],
    )
    .unwrap();
    assert_eq!(slots(&conn, &d.id), [slot(Board::Main, "guide", 1)]);
    let summary = &list_decks(&conn).unwrap()[0];
    assert_eq!(summary.main_count, 1);
}

#[test]
fn list_decks_summaries() {
    let conn = catalog();
    let krenko = create_deck(&conn, "Krenko", Some("commander")).unwrap();
    add_card(&conn, &krenko.id, &Slot::new(Board::Commander, "krenko"), 1).unwrap();
    add_card(&conn, &krenko.id, &Slot::new(Board::Main, "guide"), 1).unwrap();
    add_card(&conn, &krenko.id, &Slot::new(Board::Main, "mountain"), 30).unwrap();
    add_card(&conn, &krenko.id, &Slot::new(Board::Companion, "elf"), 1).unwrap();
    add_card(&conn, &krenko.id, &Slot::new(Board::Maybe, "cs"), 1).unwrap();
    // Writes within one millisecond get strictly increasing (so slightly
    // future) timestamps; space the decks out so wall-clock order shows.
    let pause = || std::thread::sleep(std::time::Duration::from_millis(20));
    pause();

    let burn = create_deck(&conn, "Burn", Some("modern")).unwrap();
    add_card(&conn, &burn.id, &Slot::new(Board::Main, "mountain"), 20).unwrap();
    add_card(&conn, &burn.id, &Slot::new(Board::Main, "guide"), 2).unwrap();
    add_card(&conn, &burn.id, &Slot::new(Board::Main, "bolt-m10"), 4).unwrap();
    add_card(&conn, &burn.id, &Slot::new(Board::Sideboard, "cs"), 3).unwrap();
    pause();

    let empty = create_deck(&conn, "Empty", None).unwrap();
    let gone = create_deck(&conn, "Gone", None).unwrap();
    delete_deck(&conn, &gone.id).unwrap();

    let list = list_decks(&conn).unwrap();
    let names: Vec<&str> = list.iter().map(|s| s.deck.name.as_str()).collect();
    assert_eq!(
        names,
        ["Empty", "Burn", "Krenko"],
        "most recently updated first"
    );

    let k = &list[2];
    assert_eq!(k.deck.id, krenko.id);
    assert_eq!(k.main_count, 32, "main + commander");
    assert_eq!(k.sideboard_count, 0);
    assert_eq!(
        k.color_identity,
        R | G,
        "companion counts, maybeboard doesn't"
    );
    assert_eq!(k.cover_image.as_deref(), Some("krenko/art"));

    let b = &list[1];
    assert_eq!(b.main_count, 26);
    assert_eq!(b.sideboard_count, 3);
    assert_eq!(b.color_identity, R, "sideboard doesn't count");
    assert_eq!(
        b.cover_image.as_deref(),
        Some("bolt-m10/art"),
        "most numerous non-land"
    );

    let e = &list[0];
    assert_eq!(
        (e.main_count, e.sideboard_count, e.color_identity),
        (0, 0, 0)
    );
    assert_eq!(e.cover_image, None);
    assert_eq!(e.deck, empty);

    // Editing a deck moves it to the top.
    pause();
    add_card(&conn, &krenko.id, &Slot::new(Board::Main, "bolt-m10"), 1).unwrap();
    assert_eq!(list_decks(&conn).unwrap()[0].deck.id, krenko.id);
}

#[test]
fn cover_ties_break_by_name() {
    let conn = catalog();
    let d = create_deck(&conn, "X", None).unwrap();
    add_card(&conn, &d.id, &Slot::new(Board::Main, "guide"), 2).unwrap();
    add_card(&conn, &d.id, &Slot::new(Board::Main, "bolt-m10"), 2).unwrap();
    assert_eq!(
        list_decks(&conn).unwrap()[0].cover_image.as_deref(),
        Some("guide/art"),
        "Goblin Guide sorts before Lightning Bolt"
    );
    // Only lands: no cover. The newest deck comes first, by the millisecond.
    std::thread::sleep(std::time::Duration::from_millis(2));
    let lands = create_deck(&conn, "Lands", None).unwrap();
    add_card(&conn, &lands.id, &Slot::new(Board::Main, "mountain"), 20).unwrap();
    assert_eq!(list_decks(&conn).unwrap()[0].cover_image, None);
}

#[test]
fn a_banner_is_the_pick_or_the_usual() {
    let conn = catalog();
    let id = create_deck(&conn, "X", None).unwrap().id;
    let banner = || {
        let list = deck(&conn, &id).unwrap().unwrap();
        let art = banner(&conn, &list).unwrap();
        // The deck's tile shows the same.
        assert_eq!(
            list_decks(&conn).unwrap()[0].cover_image,
            art.as_ref().map(|art| art.url.clone())
        );
        art.map(|art| art.card_id)
    };
    let pick = |card: Option<&str>| {
        let update = DeckUpdate {
            banner_card_id: Some(card.map(str::to_string)),
            ..Default::default()
        };
        update_deck(&conn, &id, &update).unwrap();
    };
    let add = |board, card: &str, copies| {
        add_card(&conn, &id, &Slot::new(board, card), copies).unwrap();
    };
    assert_eq!(banner(), None);
    add(Board::Main, "mountain", 20);
    assert_eq!(banner(), None, "a land says little");
    add(Board::Main, "bolt-m10", 2);
    add(Board::Main, "guide", 2);
    assert_eq!(banner().as_deref(), Some("guide"));
    add(Board::Main, "bolt-m10", 1);
    assert_eq!(banner().as_deref(), Some("bolt-m10"));
    // Copies count together whatever their finish and printing.
    add(Board::Main, "guide", 2);
    assert_eq!(banner().as_deref(), Some("guide"));
    add_card(&conn, &id, &foil(Board::Main, "bolt-m10"), 1).unwrap();
    add(Board::Main, "bolt-2xm", 3);
    assert_eq!(banner().as_deref(), Some("bolt-m10"));
    add(Board::Commander, "krenko", 1);
    assert_eq!(banner().as_deref(), Some("krenko"));

    // Any card will do, in the deck or not.
    pick(Some("cs"));
    assert_eq!(banner().as_deref(), Some("cs"));
    pick(Some("gone"));
    assert_eq!(banner().as_deref(), Some("krenko"));
    pick(None);
    assert_eq!(banner().as_deref(), Some("krenko"));
}

#[test]
fn a_banner_position_is_for_its_art() {
    let conn = catalog();
    let id = create_deck(&conn, "X", None).unwrap().id;
    let update = |card: Option<Option<&str>>, position| {
        let update = DeckUpdate {
            banner_card_id: card.map(|c| c.map(str::to_string)),
            banner_position: position,
            ..Default::default()
        };
        update_deck(&conn, &id, &update).unwrap();
        deck(&conn, &id).unwrap().unwrap().deck.banner_position
    };
    assert_eq!(update(None, None), None);
    assert_eq!(update(None, Some(Some(300))), Some(300));
    assert_eq!(update(None, None), Some(300));
    assert_eq!(update(None, Some(Some(-5))), Some(0));
    assert_eq!(update(None, Some(Some(5000))), Some(MAX_BANNER_POSITION));
    assert_eq!(update(Some(Some("cs")), None), None, "other art");
    assert_eq!(update(None, Some(Some(300))), Some(300));
    assert_eq!(update(Some(Some("cs")), None), Some(300), "the same art");
    assert_eq!(update(Some(None), Some(Some(20))), Some(20));
    assert_eq!(update(None, Some(None)), None);
}

#[test]
fn is_land_reads_the_front_face() {
    assert!(is_land(Some("Basic Land — Mountain")));
    assert!(is_land(Some("Land Creature — Forest Dryad")));
    assert!(is_land(Some("Artifact Land")));
    assert!(!is_land(Some("Sorcery // Land")));
    assert!(!is_land(Some("Creature — Elf")));
    assert!(!is_land(Some("Legendary Creature — Landfall Spirit")));
    assert!(!is_land(None));
}

/// `(board, card_id, finish, quantity)` of a deck, in deck order.
fn finishes_of(conn: &Connection, id: &str) -> Vec<(Board, String, Finish, u32)> {
    let list = deck(conn, id).unwrap().unwrap();
    (list.cards.into_iter())
        .map(|c| (c.board, c.card_id, c.finish, c.quantity))
        .collect()
}

#[test]
fn a_deck_has_prices() {
    let conn = catalog();
    let id = create_deck(&conn, "X", None).unwrap().id;
    let prices_on = |market| {
        let list = deck(&conn, &id).unwrap().unwrap();
        let owned = owned_counts(&conn, &id).unwrap();
        price::price(&conn, &list, &owned, market).unwrap()
    };
    let prices = || prices_on(Marketplace::TcgPlayer);
    assert_eq!(prices(), price::DeckPrice::default());

    let add = |board, card: &str, copies| {
        add_card(&conn, &id, &Slot::new(board, card), copies).unwrap();
    };
    conn.execute("UPDATE cards SET usd = 0.5 WHERE id = 'mountain'", [])
        .unwrap();
    add(Board::Main, "bolt-m10", 3);
    add(Board::Main, "mountain", 10);
    add(Board::Main, "krenko", 2);
    add(Board::Sideboard, "bolt-m10", 1);
    add(Board::Sideboard, "guide", 1);
    add(Board::Maybe, "cs", 4);
    let all = price::DeckPrice {
        total: 4. * 2. + 5. + 3.,
        sideboard: 2. + 3.,
        without_basics: 4. * 2. + 3.,
        // Bolts are $1 in 2XM.
        cheapest: 4. + 5. + 3.,
        missing: 16.,
        unpriced: 2,
    };
    assert_eq!(prices(), all);
    // Only the bolts have a price there.
    let bolts = price::DeckPrice {
        total: 4. * 1.5,
        sideboard: 1.5,
        without_basics: 4. * 1.5,
        cheapest: 4. * 0.8,
        missing: 4. * 1.5,
        unpriced: 13,
    };
    assert_eq!(prices_on(Marketplace::Cardmarket), bolts);

    // Any printing will do, and each copy counts once.
    crate::collection::add(&conn, &crate::collection::Slot::new("bolt-2xm"), 2).unwrap();
    assert_eq!(prices().missing, 16. - 2. * 2.);
    crate::collection::add(&conn, &crate::collection::Slot::new("bolt-2xm"), 9).unwrap();
    assert_eq!(prices().missing, 5. + 3.);

    // A foil can be the cheapest; what can't be played with isn't.
    conn.execute("UPDATE cards SET usd_foil = 0.25 WHERE id = 'bolt-2xm'", [])
        .unwrap();
    assert_eq!(prices().cheapest, 1. + 5. + 3.);
    for unplayable in ["digital = 1", "oversized = 1", "set_type = 'memorabilia'"] {
        let sql = format!("UPDATE cards SET {unplayable} WHERE id = 'bolt-2xm'");
        conn.execute(&sql, []).unwrap();
        assert_eq!(prices().cheapest, all.total, "{unplayable}");
        conn.execute(
            "UPDATE cards SET digital = 0, oversized = 0, set_type = '' WHERE id = 'bolt-2xm'",
            [],
        )
        .unwrap();
    }
}

/// Like [`catalog`], with the finishes some printings are made in.
fn finishes_catalog() -> Connection {
    let conn = catalog();
    for (id, finishes) in [
        ("bolt-m10", r#"["nonfoil","foil"]"#),
        ("bolt-2xm", r#"["foil","etched"]"#),
        ("guide", r#"["nonfoil"]"#),
    ] {
        conn.execute(
            "UPDATE cards SET finishes = ?2 WHERE id = ?1",
            [id, finishes],
        )
        .unwrap();
    }
    conn
}

fn foil(board: Board, card: &str) -> Slot {
    Slot {
        finish: Some(Finish::Foil),
        ..Slot::new(board, card)
    }
}

#[test]
fn copies_of_a_card_can_have_different_finishes() {
    let conn = finishes_catalog();
    let d = create_deck(&conn, "Burn", None).unwrap();
    let bolt = Slot::new(Board::Main, "bolt-m10");
    add_card(&conn, &d.id, &bolt, 4).unwrap();
    let of = |n, f| (Board::Main, "bolt-m10".to_string(), f, n);

    set_finish(&conn, &d.id, &bolt, Finish::Foil, 1).unwrap();
    assert_eq!(
        finishes_of(&conn, &d.id),
        [of(3, Finish::Nonfoil), of(1, Finish::Foil)]
    );
    let cards = deck(&conn, &d.id).unwrap().unwrap().cards;
    assert_eq!(cards[0].unit_price(Marketplace::TcgPlayer), Some(2.0));
    assert_eq!(cards[1].unit_price(Marketplace::TcgPlayer), Some(20.0));
    assert_eq!(cards[1].finishes, [Finish::Nonfoil, Finish::Foil]);
    assert_eq!(cards[1].slot(), foil(Board::Main, "bolt-m10"));

    // Each is changed on its own.
    let n = add_card(&conn, &d.id, &foil(Board::Main, "bolt-m10"), 1).unwrap();
    assert_eq!(n, 2);
    move_card(
        &conn,
        &d.id,
        &foil(Board::Main, "bolt-m10"),
        Board::Sideboard,
        1,
    )
    .unwrap();
    assert_eq!(
        finishes_of(&conn, &d.id),
        [
            of(3, Finish::Nonfoil),
            of(1, Finish::Foil),
            (Board::Sideboard, "bolt-m10".into(), Finish::Foil, 1)
        ]
    );

    // More than there are is all of them, and they merge.
    set_finish(&conn, &d.id, &bolt, Finish::Foil, 99).unwrap();
    assert_eq!(finishes_of(&conn, &d.id)[0], of(4, Finish::Foil));

    let copy = duplicate_deck(&conn, &d.id, "Copy").unwrap();
    assert_eq!(finishes_of(&conn, &copy.id), finishes_of(&conn, &d.id));
}

#[test]
fn only_finishes_the_printing_is_made_in() {
    let conn = finishes_catalog();
    let d = create_deck(&conn, "Burn", None).unwrap();
    let guide = Slot::new(Board::Main, "guide");
    add_card(&conn, &d.id, &guide, 1).unwrap();
    let before = updated_at(&conn, &d.id);
    assert!(matches!(
        set_finish(&conn, &d.id, &guide, Finish::Foil, 1),
        Err(Error::UnavailableFinish { finish: "foil", .. })
    ));
    assert!(matches!(
        add_card(&conn, &d.id, &foil(Board::Main, "guide"), 1),
        Err(Error::UnavailableFinish { .. })
    ));
    assert_eq!(updated_at(&conn, &d.id), before);

    // A foil-only printing is foil without being told.
    add_card(&conn, &d.id, &Slot::new(Board::Main, "bolt-2xm"), 2).unwrap();
    assert_eq!(finishes_of(&conn, &d.id)[1].2, Finish::Foil);
}

#[test]
fn another_printing_keeps_the_finish_it_can() {
    let conn = finishes_catalog();
    let d = create_deck(&conn, "Burn", None).unwrap();
    let bolt = Slot::new(Board::Main, "bolt-m10");
    add_card(&conn, &d.id, &bolt, 3).unwrap();
    set_finish(&conn, &d.id, &bolt, Finish::Foil, 1).unwrap();
    let of = |id: &str, f, n| (Board::Main, id.to_string(), f, n);

    set_printing(&conn, &d.id, &foil(Board::Main, "bolt-m10"), "bolt-2xm").unwrap();
    assert_eq!(
        finishes_of(&conn, &d.id),
        [
            of("bolt-2xm", Finish::Foil, 1),
            of("bolt-m10", Finish::Nonfoil, 2)
        ]
    );
    // Not made in nonfoil: these join the foil one.
    set_printing(&conn, &d.id, &bolt, "bolt-2xm").unwrap();
    assert_eq!(finishes_of(&conn, &d.id), [of("bolt-2xm", Finish::Foil, 3)]);
}

#[test]
fn every_card_gets_its_cheapest_printing() {
    let conn = finishes_catalog();
    let id = create_deck(&conn, "Burn", None).unwrap().id;
    let cheapen = |market| use_cheapest_printings(&conn, &id, market).unwrap();
    let set = |sql: &str| {
        conn.execute(&format!("UPDATE cards SET {sql}"), [])
            .unwrap();
    };
    assert_eq!(cheapen(Marketplace::TcgPlayer), 0);

    let bolt = Slot::new(Board::Main, "bolt-m10");
    add_card(&conn, &id, &bolt, 3).unwrap();
    add_card(&conn, &id, &foil(Board::Main, "bolt-m10"), 1).unwrap();
    add_card(&conn, &id, &Slot::new(Board::Maybe, "bolt-m10"), 1).unwrap();
    add_card(&conn, &id, &Slot::new(Board::Main, "guide"), 2).unwrap();
    // No price.
    add_card(&conn, &id, &Slot::new(Board::Main, "cs"), 1).unwrap();
    let of = |board, id: &str, f, n| (board, id.to_string(), f, n);

    // The other printing isn't made in nonfoil, so that price doesn't count.
    set("usd_foil = 3 WHERE id = 'bolt-2xm'");
    assert_eq!(cheapen(Marketplace::TcgPlayer), 1);
    let bolts = |card: &str, f| {
        let mut all = finishes_of(&conn, &id);
        all.retain(|c| c.1.starts_with("bolt"));
        assert_eq!(
            all,
            [of(Board::Main, card, f, 4), of(Board::Maybe, card, f, 1)]
        );
    };
    bolts("bolt-m10", Finish::Nonfoil);

    // A foil that costs less, etched if that's all there is.
    set("usd_foil = 0.5, finishes = '[\"etched\"]' WHERE id = 'bolt-2xm'");
    assert_eq!(cheapen(Marketplace::TcgPlayer), 5);
    bolts("bolt-2xm", Finish::Etched);
    let list = deck(&conn, &id).unwrap().unwrap();
    let price = price::price(&conn, &list, &HashMap::new(), Marketplace::TcgPlayer).unwrap();
    assert_eq!(price.total, price.cheapest);

    // Nothing to gain: what's there stays, and the deck isn't touched.
    set("usd = 0.5 WHERE id = 'bolt-m10'");
    let before = updated_at(&conn, &id);
    assert_eq!(cheapen(Marketplace::TcgPlayer), 0);
    assert_eq!(updated_at(&conn, &id), before);

    // Only one of them has a price there.
    assert_eq!(cheapen(Marketplace::Cardmarket), 5);
    bolts("bolt-m10", Finish::Nonfoil);

    delete_deck(&conn, &id).unwrap();
    assert!(matches!(
        use_cheapest_printings(&conn, &id, Marketplace::TcgPlayer),
        Err(Error::NotFound(_))
    ));
}

#[test]
fn text_lists_carry_finishes_if_asked() {
    let conn = finishes_catalog();
    let text = "Deck\n2 Lightning Bolt (M10) 146\n1 Lightning Bolt (M10) 146 *F*\n\
                1 Goblin Guide (ZEN) 126 *F*\n";
    let (d, report) = import_text(&conn, None, text, None).unwrap();
    assert_eq!(report.cards_added, 4);
    let of = |id: &str, f, n| (Board::Main, id.to_string(), f, n);
    let expected = [
        // Not made in foil.
        of("guide", Finish::Nonfoil, 1),
        of("bolt-m10", Finish::Nonfoil, 2),
        of("bolt-m10", Finish::Foil, 1),
    ];
    assert_eq!(finishes_of(&conn, &d.id), expected);

    let marked = export_text(&conn, &d.id, Style::Arena, true).unwrap().text;
    assert_eq!(marked.matches("*F*").count(), 1, "{marked}");
    let (copy, _) = import_text(&conn, None, &marked, None).unwrap();
    assert_eq!(finishes_of(&conn, &copy.id), expected);
    // MTG Arena takes no marks.
    let plain = export_text(&conn, &d.id, Style::Arena, false).unwrap().text;
    assert!(!plain.contains('*'), "{plain}");

    replace_from_text(&conn, &d.id, "3 Lightning Bolt (M10) 146").unwrap();
    assert_eq!(
        finishes_of(&conn, &d.id),
        [of("bolt-m10", Finish::Nonfoil, 3)]
    );
}

#[test]
fn finishes_make_no_difference_to_legality() {
    let conn = finishes_catalog();
    let d = create_deck(&conn, "Burn", Some("modern")).unwrap();
    let bolt = Slot::new(Board::Main, "bolt-m10");
    add_card(&conn, &d.id, &bolt, 5).unwrap();
    let together = check_legality(&conn, &d.id).unwrap();
    set_finish(&conn, &d.id, &bolt, Finish::Foil, 2).unwrap();
    assert_eq!(check_legality(&conn, &d.id).unwrap(), together);
}

#[test]
fn owned_counts_for_deck_cards() {
    let conn = catalog();
    let d = create_deck(&conn, "Burn", None).unwrap();
    add_card(&conn, &d.id, &Slot::new(Board::Main, "bolt-m10"), 4).unwrap();
    add_card(&conn, &d.id, &Slot::new(Board::Main, "guide"), 4).unwrap();
    crate::collection::add(&conn, &crate::collection::Slot::new("bolt-2xm"), 2).unwrap();
    crate::collection::add(&conn, &crate::collection::Slot::new("bolt-m10"), 1).unwrap();
    crate::collection::add(&conn, &crate::collection::Slot::new("cs"), 1).unwrap();
    let owned = owned_counts(&conn, &d.id).unwrap();
    assert_eq!(owned, HashMap::from([("o-bolt".to_string(), 3)]));
}

#[test]
fn merge_slots_sums_repeated_lines() {
    let conn = catalog();
    let entry = |line, board, quantity, card_id: &str| ResolvedEntry {
        entry: decklist::ParsedEntry {
            line,
            board,
            quantity,
            name: String::new(),
            ..Default::default()
        },
        card_id: card_id.into(),
        oracle_id: format!("o-{card_id}"),
        name: String::new(),
        printing_matched: true,
    };
    let merged = merge_slots(
        &conn,
        &[
            entry(1, Board::Main, 2, "a"),
            entry(2, Board::Main, 1, "b"),
            entry(3, Board::Sideboard, 1, "a"),
            entry(4, Board::Main, 2, "a"),
            entry(5, Board::Main, 0, "c"),
        ],
    )
    .unwrap();
    let got: Vec<(&str, &str, u32)> = merged
        .iter()
        .map(|s| (s.key.board.as_str(), s.key.card_id.as_str(), s.quantity))
        .collect();
    assert_eq!(got, [("main", "a", 4), ("main", "b", 1), ("side", "a", 1)]);
}

// ---------------------------------------------------------------------------
// Categories

fn strings(names: &[&str]) -> Vec<String> {
    names.iter().map(|n| n.to_string()).collect()
}

/// The categories of each of a deck's slots, by printing.
fn categorized(conn: &Connection, id: &str) -> Vec<(String, String)> {
    (deck(conn, id).unwrap().unwrap().cards.into_iter())
        .map(|c| (c.card_id, c.categories.join(", ")))
        .collect()
}

fn pairs(all: &[(&str, &str)]) -> Vec<(String, String)> {
    (all.iter())
        .map(|(card, names)| (card.to_string(), names.to_string()))
        .collect()
}

/// A deck with some categories: two printings of Lightning Bolt, and an elf on
/// the sideboard.
fn categorized_deck(conn: &Connection) -> String {
    let d = create_deck(conn, "Burn", None).unwrap().id;
    for (board, card) in [
        (Board::Main, "bolt-m10"),
        (Board::Main, "bolt-2xm"),
        (Board::Main, "guide"),
        (Board::Sideboard, "elf"),
    ] {
        add_card(conn, &d, &Slot::new(board, card), 1).unwrap();
    }
    categories::set(conn, &d, "o-bolt", &strings(&["Removal", "Burn"])).unwrap();
    categories::set(conn, &d, "o-elf", &strings(&["Ramp"])).unwrap();
    d
}

#[test]
fn a_card_has_categories_on_every_board() {
    let conn = catalog();
    let d = categorized_deck(&conn);
    let all = [
        ("guide", ""),
        ("bolt-2xm", "Burn, Removal"),
        ("bolt-m10", "Burn, Removal"),
        ("elf", "Ramp"),
    ];
    assert_eq!(categorized(&conn, &d), pairs(&all));

    // Another deck has its own.
    let other = create_deck(&conn, "Elves", None).unwrap().id;
    add_card(&conn, &other, &Slot::new(Board::Main, "elf"), 1).unwrap();
    assert_eq!(categorized(&conn, &other), pairs(&[("elf", "")]));

    // They stay with a card that moves, or leaves and comes back.
    let side = Slot::new(Board::Sideboard, "elf");
    move_card(&conn, &d, &side, Board::Maybe, 1).unwrap();
    assert_eq!(categorized(&conn, &d)[3].1, "Ramp");
    let maybe = Slot::new(Board::Maybe, "elf");
    set_quantity(&conn, &d, &maybe, 0).unwrap();
    let cards = deck(&conn, &d).unwrap().unwrap().cards;
    assert_eq!(categories::of_deck(&cards), ["Burn", "Removal"]);
    add_card(&conn, &d, &Slot::new(Board::Main, "elf"), 1).unwrap();
    assert!(categorized(&conn, &d).contains(&("elf".into(), "Ramp".into())));

    let copy = duplicate_deck(&conn, &d, "Copy").unwrap().id;
    assert_eq!(categorized(&conn, &copy), categorized(&conn, &d));
    delete_deck(&conn, &d).unwrap();
    assert_eq!(categorized(&conn, &copy).len(), 4);
    let left = "SELECT count(*) FROM deck_categories WHERE deck_id = ?1";
    let left: i64 = conn.query_row(left, [&d], |r| r.get(0)).unwrap();
    assert_eq!(left, 0);
}

#[test]
fn a_deck_spells_a_category_one_way() {
    let conn = catalog();
    let d = categorized_deck(&conn);
    let add = |card: &str, names: &[&str]| categories::add(&conn, &d, card, &strings(names));
    assert_eq!(
        add("o-guide", &["BURN", " ramp", "Early  game"]).unwrap(),
        ["Burn", "Early game", "Ramp"]
    );
    let gone = strings(&["early game", "ramp", "not there"]);
    assert_eq!(
        categories::remove(&conn, &d, "o-guide", &gone).unwrap(),
        ["Burn"]
    );
    assert_eq!(categories::set(&conn, &d, "o-guide", &[]).unwrap(), [""; 0]);

    assert!(matches!(add("o-guide", &["#"]), Err(Error::BlankCategory)));
    let many: Vec<String> = (0..=MAX_CARD_CATEGORIES).map(|i| i.to_string()).collect();
    assert!(matches!(
        categories::set(&conn, &d, "o-guide", &many),
        Err(Error::TooManyCategories)
    ));
    categories::set(&conn, &d, "o-guide", &many[1..]).unwrap();
    assert!(matches!(
        categories::set(&conn, "nope", "o-guide", &[]),
        Err(Error::NotFound(_))
    ));
}

#[test]
fn categories_are_renamed_and_deleted() {
    let conn = catalog();
    let d = categorized_deck(&conn);
    // One that isn't in the deck now.
    set_quantity(&conn, &d, &Slot::new(Board::Sideboard, "elf"), 0).unwrap();
    categories::add(&conn, &d, "o-guide", &strings(&["Burn", "Early"])).unwrap();
    let names = |card: &str| {
        let all = categories::by_card(&conn, &d).unwrap();
        all.get(card).map(|names| names.join(", "))
    };

    categories::rename(&conn, &d, "ramp", "Mana").unwrap();
    assert_eq!(names("o-elf").unwrap(), "Mana");
    categories::rename(&conn, &d, "Burn", "burn").unwrap();
    assert_eq!(names("o-bolt").unwrap(), "burn, Removal");
    // Into one that's there already.
    categories::rename(&conn, &d, "burn", "REMOVAL").unwrap();
    assert_eq!(names("o-bolt").unwrap(), "Removal");
    assert_eq!(names("o-guide").unwrap(), "Early, Removal");
    assert!(matches!(
        categories::rename(&conn, &d, "Early", " "),
        Err(Error::BlankCategory)
    ));

    categories::delete(&conn, &d, "removal").unwrap();
    assert_eq!(names("o-bolt"), None);
    assert_eq!(names("o-guide").unwrap(), "Early");
    assert_eq!(slots(&conn, &d).len(), 3, "the cards stay");
}

#[test]
fn only_what_changes_counts_as_an_edit() {
    let conn = catalog();
    let d = categorized_deck(&conn);
    let mut last = updated_at(&conn, &d);
    let mut edited = |what: &str, edit: &dyn Fn()| {
        edit();
        let now = updated_at(&conn, &d);
        let changed = now > last;
        last = now;
        assert!(!what.is_empty());
        changed
    };
    let ramp = strings(&["ramp"]);
    assert!(!edited("the same", &|| {
        categories::add(&conn, &d, "o-elf", &ramp).unwrap();
    }));
    assert!(!edited("not there", &|| {
        categories::delete(&conn, &d, "Draw").unwrap();
    }));
    assert!(edited("a new one", &|| {
        categories::add(&conn, &d, "o-guide", &ramp).unwrap();
    }));
    assert!(edited("a name", &|| {
        categories::rename(&conn, &d, "Ramp", "Mana").unwrap();
    }));
}

#[test]
fn suggestions_come_from_other_decks_first() {
    let conn = catalog();
    let here = categorized_deck(&conn);
    assert_eq!(
        categories::suggestions(&conn, &here).unwrap(),
        ["Card draw", "Board wipes", "Protection", "Win conditions"],
        "but for those it has"
    );
    for (name, names) in [
        ("A", &["Goblins", "Lords"][..]),
        ("B", &["Lords", "ramp"]),
        ("Deleted", &["Gone"]),
    ] {
        let d = create_deck(&conn, name, None).unwrap().id;
        categories::set(&conn, &d, "o-krenko", &strings(names)).unwrap();
        categories::set(&conn, &d, "o-guide", &strings(names)).unwrap();
        if name == "Deleted" {
            delete_deck(&conn, &d).unwrap();
        }
    }
    let got = categories::suggestions(&conn, &here).unwrap();
    assert_eq!(got[..3], ["Lords", "Goblins", "Card draw"]);
}

#[test]
fn a_list_brings_its_categories() {
    let conn = catalog();
    let list = "2 Lightning Bolt (M10) 146 [Removal]\n1 Lightning Bolt (2XM) 129 [burn,Instant]\n\
                1 Goblin Guide [Creature,Burn]\n1 Llanowar Elves [Land]\n1 Counterspell";
    let (d, _) = import_text(&conn, None, list, None).unwrap();
    let all = [
        ("cs", ""),
        ("guide", "burn"),
        ("bolt-2xm", "burn, Removal"),
        ("bolt-m10", "burn, Removal"),
        // Not its type, so someone meant something by it.
        ("elf", "Land"),
    ];
    assert_eq!(categorized(&conn, &d.id), pairs(&all));

    // One without any says nothing about them.
    replace_from_text(&conn, &d.id, "4 Lightning Bolt (M10) 146\n1 Goblin Guide").unwrap();
    assert_eq!(categorized(&conn, &d.id)[1].1, "burn, Removal");
    // One with some says what the cards on it have.
    replace_from_text(&conn, &d.id, "4 Lightning Bolt #Reach\n1 Goblin Guide").unwrap();
    assert!(categorized(&conn, &d.id).iter().any(|c| c.1 == "Reach"));
    assert!(categorized(&conn, &d.id).contains(&("guide".into(), "".into())));

    let out = export_text(&conn, &d.id, Style::Moxfield, false)
        .unwrap()
        .text;
    assert!(out.contains(" #Reach\n"), "{out}");
    let (again, _) = import_text(&conn, None, &out, None).unwrap();
    assert_eq!(categorized(&conn, &again.id), categorized(&conn, &d.id));
}

// ---------------------------------------------------------------------------
// Text import / export and legality (use `decklist` and `legality`)

const BURN: &str = "\
About
Name Mono-Red Burn

Deck
4 Lightning Bolt (M10) 146
2 Lightning Bolt (2XM) 129
2 Goblin Guide
1 Lightning Bolt (XXX) 999
20 Mountain
3 Nonexistent Card

Sideboard
2 Counterspell
";

#[test]
fn someones_public_deck_is_looked_at_or_copied() {
    use crate::sync::protocol::{DeckCardRow, DeckCategoriesRow, DeckRow, DeckStats, Person};

    let conn = catalog();
    let card = |board: &str, id: &str, oracle: &str, quantity| DeckCardRow {
        deck_id: "theirs".into(),
        board: board.into(),
        card_id: id.into(),
        finish: "foil".into(),
        oracle_id: oracle.into(),
        quantity,
        updated_at: 1,
    };
    let shared = PublicDeck {
        owner: Person::default(),
        deck: DeckRow {
            id: "theirs".into(),
            name: "Burn".into(),
            // From a version that knows more than this one.
            format: Some("newformat".into()),
            description: "Win.".into(),
            banner_card_id: Some("cs".into()),
            banner_position: Some(400),
            bracket: Some(1),
            public: true,
            deleted: false,
            created_at: 1,
            updated_at: 2,
        },
        cards: vec![
            card("main", "bolt-m10", "o-bolt", 4),
            card("newboard", "guide", "o-guide", 1),
            card("side", "left-the-catalog", "o-bolt", 2),
        ],
        categories: vec![DeckCategoriesRow {
            deck_id: "theirs".into(),
            oracle_id: "o-bolt".into(),
            categories: vec!["Burn".into()],
            updated_at: 1,
        }],
        stats: DeckStats::default(),
        liked: false,
    };
    let look = |c: &Connection, id: &str| Ok::<_, Error>(deck(c, id)?.unwrap());
    let seen = preview_public(&conn, &shared, look).unwrap();
    assert!(list_decks(&conn).unwrap().is_empty(), "nothing is kept");
    assert_ne!(seen.deck.id, "theirs");
    assert_eq!(seen.deck.name, "Burn");
    assert_eq!(seen.deck.format.as_deref(), Some("newformat"));
    assert_eq!(seen.deck.description, "Win.");
    assert_eq!(seen.deck.banner_position, Some(400));
    assert_eq!(seen.deck.bracket, Some(Bracket::Exhibition));
    let cards: Vec<_> = (seen.cards.iter())
        .map(|c| (c.board, c.card_id.as_str(), c.finish, c.quantity))
        .collect();
    assert_eq!(
        cards,
        [
            (Board::Main, "bolt-m10", Finish::Foil, 4),
            (Board::Sideboard, "left-the-catalog", Finish::Foil, 2),
        ]
    );
    assert!(seen.cards.iter().all(|c| c.categories == ["Burn"]));

    let copy = copy_public(&conn, &shared).unwrap();
    assert!(!copy.public);
    let kept = look(&conn, &copy.id).unwrap();
    assert_eq!(kept.cards.len(), 2);
    assert_eq!(categories::of_deck(&kept.cards), ["Burn"]);
    assert_eq!(list_decks(&conn).unwrap().len(), 1);
}

#[test]
fn a_preview_leaves_no_deck() {
    let conn = catalog();
    let main = preview(&conn, None, BURN, Some("Modern"), |c, id| {
        let list = deck(c, id)?.unwrap();
        Ok::<_, Error>((list.deck.name.clone(), list.count(Board::Main)))
    })
    .unwrap();
    assert_eq!(main, ("Mono-Red Burn".to_string(), 29));
    let decks: i64 = conn
        .query_row("SELECT count(*) FROM decks", [], |r| r.get(0))
        .unwrap();
    let slots: i64 = conn
        .query_row("SELECT count(*) FROM deck_cards", [], |r| r.get(0))
        .unwrap();
    assert_eq!((decks, slots), (0, 0));
}

#[test]
fn import_text_creates_a_deck() {
    let conn = catalog();
    let (d, report) = import_text(&conn, None, BURN, Some("Modern")).unwrap();
    assert_eq!(d.name, "Mono-Red Burn");
    assert_eq!(d.format.as_deref(), Some("modern"));

    let got = slots(&conn, &d.id);
    let bolts: u32 = got
        .iter()
        .filter(|(b, c, _)| *b == Board::Main && c.starts_with("bolt"))
        .map(|s| s.2)
        .sum();
    assert_eq!(bolts, 7);
    assert!(got.contains(&slot(Board::Main, "bolt-m10", 4)), "{got:?}");
    assert!(got.contains(&slot(Board::Main, "guide", 2)));
    assert!(got.contains(&slot(Board::Main, "mountain", 20)));
    assert!(got.contains(&slot(Board::Sideboard, "cs", 2)));
    // One row per slot: the inexact bolt merged into its default printing's.
    assert_eq!(raw_rows(&conn, &d.id).len(), got.len());

    assert_eq!(report.cards_added, 4 + 2 + 2 + 1 + 20 + 2);
    assert_eq!(report.unresolved.len(), 1);
    assert_eq!(report.unresolved[0].name, "Nonexistent Card");
    assert_eq!(report.unresolved[0].quantity, 3);
    assert_eq!(report.inexact.len(), 1);
    assert_eq!(
        report.inexact[0].entry.collector_number.as_deref(),
        Some("999")
    );
    assert!(report.errors.is_empty());
}

#[test]
fn import_text_names_and_errors() {
    let conn = catalog();
    let (d, _) = import_text(&conn, Some("Mine"), BURN, None).unwrap();
    assert_eq!(d.name, "Mine");
    let (d, report) = import_text(&conn, Some("  "), "4 Lightning Bolt\n", None).unwrap();
    assert_eq!(d.name, "Imported deck");
    assert_eq!(report.cards_added, 4);

    // On an error, no deck is created.
    let before = list_decks(&conn).unwrap().len();
    assert!(matches!(
        import_text(&conn, None, BURN, Some("nope")),
        Err(Error::UnknownFormat(_))
    ));
    assert_eq!(list_decks(&conn).unwrap().len(), before);
}

#[test]
fn replace_from_text_keeps_the_deck() {
    let conn = catalog();
    let d = create_deck(&conn, "Burn", Some("modern")).unwrap();
    add_card(&conn, &d.id, &Slot::new(Board::Main, "bolt-m10"), 4).unwrap();
    add_card(&conn, &d.id, &Slot::new(Board::Main, "elf"), 4).unwrap();
    let bolt_row = deck(&conn, &d.id).unwrap().unwrap().cards[0].id.clone();

    let report = replace_from_text(
        &conn,
        &d.id,
        "4 Lightning Bolt (M10) 146\n2 Goblin Guide\n\n1 Counterspell\n",
    )
    .unwrap();
    assert_eq!(report.cards_added, 7);
    assert_eq!(
        slots(&conn, &d.id),
        [
            slot(Board::Main, "guide", 2),
            slot(Board::Main, "bolt-m10", 4),
            slot(Board::Sideboard, "cs", 1)
        ]
    );
    let list = deck(&conn, &d.id).unwrap().unwrap();
    assert_eq!(list.deck.name, "Burn");
    assert_eq!(list.deck.format.as_deref(), Some("modern"));
    assert!(
        list.cards.iter().any(|c| c.id == bolt_row),
        "kept slot keeps its row"
    );
    assert!(
        raw_rows(&conn, &d.id).contains(&("main".into(), "elf".into(), 4, true)),
        "dropped slot is soft-deleted"
    );
    assert!(matches!(
        replace_from_text(&conn, "nope", "1 Lightning Bolt"),
        Err(Error::NotFound(_))
    ));

    // A list without any cards isn't one to replace them with.
    let before = slots(&conn, &d.id);
    for text in ["", "Name,Quantity\n", "4 No Such Card", "what"] {
        let replaced = replace_from_text(&conn, &d.id, text);
        assert!(matches!(replaced, Err(Error::NothingListed)), "{text}");
    }
    assert_eq!(slots(&conn, &d.id), before);
}

#[test]
fn export_round_trips() {
    let conn = catalog();
    let d = create_deck(&conn, "Krenko", None).unwrap();
    add_card(&conn, &d.id, &Slot::new(Board::Commander, "krenko"), 1).unwrap();
    add_card(&conn, &d.id, &Slot::new(Board::Main, "mountain"), 20).unwrap();
    add_card(&conn, &d.id, &Slot::new(Board::Main, "bolt-2xm"), 4).unwrap();
    add_card(&conn, &d.id, &Slot::new(Board::Main, "guide"), 2).unwrap();
    add_card(&conn, &d.id, &Slot::new(Board::Sideboard, "cs"), 2).unwrap();

    let arena = export_text(&conn, &d.id, Style::Arena, false).unwrap();
    assert!(arena.missing.is_empty());
    let text = &arena.text;
    assert!(text.contains("Krenko"), "{text}");
    // Sorted by name within a board.
    let pos = |s: &str| text.find(s).unwrap_or_else(|| panic!("{s} in {text}"));
    assert!(pos("Goblin Guide") < pos("Lightning Bolt"));
    assert!(pos("Lightning Bolt") < pos("Mountain"));
    assert!(pos("Mountain") < pos("Counterspell"));

    let (copy, report) = import_text(&conn, None, text, None).unwrap();
    assert_eq!(copy.name, "Krenko", "the Arena header carries the name");
    assert!(report.unresolved.is_empty() && report.inexact.is_empty());
    assert_eq!(slots(&conn, &copy.id), slots(&conn, &d.id));

    let mtgo = export_text(&conn, &d.id, Style::Mtgo, false).unwrap();
    assert!(mtgo.text.contains("4 Lightning Bolt"), "{}", mtgo.text);
    assert!(!mtgo.text.contains("(2XM)"));
    assert!(matches!(
        export_text(&conn, "nope", Style::Arena, false),
        Err(Error::NotFound(_))
    ));
}

#[test]
fn mtgo_commander_lists_get_their_commander_back() {
    let conn = catalog();
    let d = create_deck(&conn, "Krenko", Some("commander")).unwrap();
    add_card(&conn, &d.id, &Slot::new(Board::Commander, "krenko"), 1).unwrap();
    add_card(&conn, &d.id, &Slot::new(Board::Main, "mountain"), 20).unwrap();
    let mtgo = export_text(&conn, &d.id, Style::Mtgo, false).unwrap().text;

    // MTGO puts the commander in the sideboard; a commander format moves it back.
    let (copy, _) = import_text(&conn, None, &mtgo, Some("commander")).unwrap();
    assert_eq!(slots(&conn, &copy.id), slots(&conn, &d.id));
    replace_from_text(&conn, &copy.id, &mtgo).unwrap();
    assert_eq!(slots(&conn, &copy.id), slots(&conn, &d.id));

    // Not a commander format: the sideboard stays a sideboard.
    let (plain, _) = import_text(&conn, None, &mtgo, Some("modern")).unwrap();
    assert!(slots(&conn, &plain.id).contains(&slot(Board::Sideboard, "krenko", 1)));
}

#[test]
fn legality_without_format_is_empty() {
    let conn = catalog();
    let d = create_deck(&conn, "Pile", None).unwrap();
    add_card(&conn, &d.id, &Slot::new(Board::Main, "bolt-m10"), 40).unwrap();
    assert_eq!(check_legality(&conn, &d.id).unwrap(), []);
}

#[test]
fn legality_checks_the_deck_format() {
    let conn = catalog();
    let d = create_deck(&conn, "Burn", Some("modern")).unwrap();
    add_card(&conn, &d.id, &Slot::new(Board::Main, "bolt-m10"), 4).unwrap();
    let issues = check_legality(&conn, &d.id).unwrap();
    // 4 cards: too few for Modern; the fixture marks nothing legal.
    assert!(
        issues
            .iter()
            .any(|i| matches!(i.kind, legality::IssueKind::TooFewCards { count: 4, .. })),
        "{issues:?}"
    );
    assert!(
        issues
            .iter()
            .any(|i| i.kind == legality::IssueKind::NotLegal
                && i.card_id.as_deref() == Some("bolt-m10")),
        "{issues:?}"
    );
}

/// Smoke test on the real catalog with a scratch user database:
/// `cargo test --release -p scrollrack-core decks_real_db -- --ignored --nocapture`.
#[test]
#[ignore]
fn decks_real_db() {
    let catalog = std::env::var("SCROLLRACK_DB")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|_| {
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data/scrollrack.sqlite")
        });
    if !catalog.exists() {
        eprintln!("no database at {}", catalog.display());
        return;
    }
    let dir = std::env::temp_dir().join(format!("scrollrack-decks-bench-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let conn = db::open_user(dir.join("user.sqlite"), &catalog).unwrap();

    // 30 decks of 100 distinct cards each (commander-style).
    let ids: Vec<String> = conn
        .prepare(
            "SELECT id FROM cards WHERE is_default = 1 AND layout = 'normal'
             ORDER BY id LIMIT 3000",
        )
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    let t = std::time::Instant::now();
    let mut decks = Vec::new();
    for (n, chunk) in ids.chunks(100).enumerate() {
        let d = create_deck(&conn, &format!("Deck {n}"), Some("commander")).unwrap();
        add_card(&conn, &d.id, &Slot::new(Board::Commander, &chunk[0]), 1).unwrap();
        for id in &chunk[1..] {
            add_card(&conn, &d.id, &Slot::new(Board::Main, id), 1).unwrap();
        }
        decks.push(d);
    }
    eprintln!("3000 add_card calls: {:?}", t.elapsed());

    let time = |label: &str, f: &mut dyn FnMut()| {
        let mut times = Vec::new();
        for _ in 0..5 {
            let t = std::time::Instant::now();
            f();
            times.push(t.elapsed());
        }
        times.sort();
        eprintln!("{label}: median {:?} (min {:?})", times[2], times[0]);
    };
    let id = decks[0].id.clone();
    time("deck() 100 cards", &mut || {
        let l = deck(&conn, &id).unwrap().unwrap();
        assert_eq!(l.cards.len(), 100);
    });
    time("list_decks() 30 decks", &mut || {
        let l = list_decks(&conn).unwrap();
        assert_eq!(l.len(), 30);
        assert!(l.iter().all(|s| s.main_count == 100));
    });
    time("owned_counts()", &mut || {
        owned_counts(&conn, &id).unwrap();
    });
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_shopping_list() {
    use shopping::{Cart, cart, missing};
    let conn = catalog();
    let deck = create_deck(&conn, "Burn", None).unwrap();
    for (board, card, copies) in [
        (Board::Main, "bolt-m10", 3),
        (Board::Sideboard, "bolt-2xm", 1),
        (Board::Main, "guide", 4),
        (Board::Main, "krenko", 1),
        (Board::Main, "mountain", 10),
        (Board::Maybe, "cs", 4),
    ] {
        add_card(&conn, &deck.id, &Slot::new(board, card), copies).unwrap();
    }
    for (card, copies) in [("bolt-2xm", 1), ("guide", 4), ("mountain", 2)] {
        crate::collection::add(&conn, &crate::collection::Slot::new(card), copies).unwrap();
    }
    let missing = |market| {
        let list = super::deck(&conn, &deck.id).unwrap().unwrap();
        let owned = owned_counts(&conn, &deck.id).unwrap();
        missing(&conn, &list, &owned, market).unwrap()
    };
    let cards = missing(Marketplace::TcgPlayer);
    let told: Vec<(&str, u32, u32, Option<f64>, bool)> = (cards.iter())
        .map(|c| (c.name.as_str(), c.quantity, c.needed, c.price, c.basic_land))
        .collect();
    let mountain = cards[2].price;
    assert_eq!(
        told,
        [
            ("Krenko, Mob Boss", 1, 1, None, false),
            // In the cheapest printing, whichever the deck has.
            ("Lightning Bolt", 3, 4, Some(1.0), false),
            ("Mountain", 8, 10, mountain, true),
        ]
    );
    assert_eq!(missing(Marketplace::Cardmarket)[1].price, Some(0.8));

    let spells = || cards.iter().filter(|c| !c.basic_land);
    assert_eq!(
        shopping::text(spells()),
        "1 Krenko, Mob Boss\n3 Lightning Bolt\n"
    );
    assert_eq!(
        cart(Marketplace::TcgPlayer, spells()),
        Cart::Filled(
            "https://www.tcgplayer.com/massentry?productline=Magic\
             &c=1%20Krenko%2C%20Mob%20Boss%7C%7C3%20Lightning%20Bolt"
                .into()
        )
    );
    assert!(matches!(
        cart(Marketplace::Cardmarket, spells()),
        Cart::Paste(_)
    ));
    // More than fits in a link.
    let many = std::iter::repeat_n(&cards[0], 400);
    assert!(matches!(cart(Marketplace::TcgPlayer, many), Cart::Paste(_)));
}
