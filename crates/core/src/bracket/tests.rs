use std::collections::BTreeSet;

use super::*;
use crate::combos::tests::{combo, store_with};
use crate::decks::tests::catalog;
use crate::decks::{self, Slot, add_card, create_deck};

fn look(conn: &Connection, store: Option<&Store>, id: &str) -> Option<Estimate> {
    let list = decks::deck(conn, id).unwrap().unwrap();
    estimate(conn, store, &list).unwrap()
}

/// What was found, and the bracket for each and for all of it.
fn titles(estimate: &Estimate) -> (Vec<(String, u8)>, u8) {
    let found = estimate.found.iter();
    (
        found.map(|f| (f.title(), f.least.number())).collect(),
        estimate.bracket.number(),
    )
}

fn set(conn: &Connection, card: &str, column: &str, value: &str) {
    let sql = format!("UPDATE cards SET {column} = ?2 WHERE id = ?1");
    assert_eq!(conn.execute(&sql, [card, value]).unwrap(), 1);
}

#[test]
fn the_limits_of_the_brackets() {
    for (kind, brackets) in [
        // The bracket for none, one, two and so on.
        (Kind::GameChangers, &[2, 3, 3, 3, 4, 4, 4, 5, 5][..]),
        (Kind::FastMana, &[2, 4, 4, 4, 5]),
        (Kind::ExtraTurns, &[2, 2, 4, 4, 4]),
        (Kind::Combos, &[2, 4, 4, 4, 4]),
        (Kind::LandDenial, &[2, 5, 5]),
    ] {
        for (count, bracket) in brackets.iter().enumerate() {
            let least = kind.least(count as u32).number();
            assert_eq!(least, *bracket, "{count} {kind:?}");
        }
    }
}

#[test]
fn only_commander_decks_have_a_bracket() {
    let conn = catalog();
    let deck = |format| create_deck(&conn, "Deck", format).unwrap().id;
    let add = |id: &str, board, card| add_card(&conn, id, &Slot::new(board, card), 1).unwrap();
    let bracket = |id: &str| look(&conn, None, id).map(|e| e.bracket);

    let commander = deck(Some("commander"));
    assert_eq!(bracket(&commander), None, "nothing in it");
    add(&commander, Board::Maybe, "guide");
    assert_eq!(bracket(&commander), None, "nor for sure");
    add(&commander, Board::Main, "guide");
    assert_eq!(bracket(&commander), Some(Bracket::Battlecruiser));

    set(&conn, "elf", "game_changer", "1");
    let brawl = deck(Some("brawl"));
    add(&brawl, Board::Commander, "krenko");
    add(&brawl, Board::Main, "elf");
    assert_eq!(bracket(&brawl), None);

    for (board, card, expected) in [
        (Board::Main, "guide", None),
        (Board::Main, "elf", Some(Bracket::Clash)),
        (Board::Commander, "krenko", Some(Bracket::Battlecruiser)),
    ] {
        let none = deck(None);
        add(&none, board, card);
        assert_eq!(bracket(&none), expected, "{card}");
    }
}

#[test]
fn what_raises_a_bracket() {
    let conn = catalog();
    set(&conn, "elf", "game_changer", "1");
    set(&conn, "cs", "game_changer", "1");
    set(&conn, "cs", "name", "Mox Opal // Mox Opal");
    // Not one of them, whatever it's called.
    set(&conn, "mountain", "name", "Mana Vault");
    set(&conn, "guide", "oracle_text_plain", "Take an extra turn.");
    set(&conn, "bolt-m10", "name", "Boom // Bust");
    let id = create_deck(&conn, "Deck", Some("commander")).unwrap().id;
    let add = |board, card, n| {
        add_card(&conn, &id, &Slot::new(board, card), n).unwrap();
        titles(&look(&conn, None, &id).unwrap())
    };
    let found = |found: &[(&str, u8)], bracket| {
        let found = found.iter().map(|(t, b)| (t.to_string(), *b)).collect();
        (found, bracket)
    };

    assert_eq!(add(Board::Main, "mountain", 9), found(&[], 2));
    // Fine anywhere.
    let turn = ("1 extra-turn card", 2);
    assert_eq!(add(Board::Main, "guide", 1), found(&[turn], 2));
    // The sideboard isn't played with.
    assert_eq!(add(Board::Sideboard, "bolt-m10", 1), found(&[turn], 2));
    assert_eq!(
        add(Board::Commander, "elf", 1),
        found(&[("1 game changer", 3), turn], 3)
    );
    let fast = ("1 of them fast mana", 4);
    assert_eq!(
        add(Board::Main, "cs", 1),
        found(&[("2 game changers", 3), fast, turn], 4)
    );
    let turns = ("2 extra-turn cards", 4);
    assert_eq!(
        add(Board::Main, "guide", 1),
        found(&[("2 game changers", 3), fast, turns], 4)
    );
    let denial = ("1 source of mass land denial", 5);
    assert_eq!(
        add(Board::Companion, "bolt-m10", 1),
        found(&[("2 game changers", 3), fast, turns, denial], 5)
    );

    let estimate = look(&conn, None, &id).unwrap();
    assert_eq!(
        estimate.found[0].what,
        ["Llanowar Elves", "Mox Opal // Mox Opal"]
    );
    assert!(!estimate.combos_known);
}

#[test]
fn combos_count_once_they_are_known() {
    let conn = catalog();
    let id = create_deck(&conn, "Deck", Some("commander")).unwrap().id;
    for card in ["krenko", "guide"] {
        add_card(&conn, &id, &Slot::new(Board::Main, card), 1).unwrap();
    }
    let empty = Store::open(":memory:".as_ref()).unwrap();
    let unknown = look(&conn, Some(&empty), &id).unwrap();
    assert_eq!((unknown.bracket.number(), unknown.combos_known), (2, false));

    let with = |result: &str| {
        let mut combo = combo("pair", 1, &["o-krenko", "o-guide"]);
        combo["produces"][2]["feature"]["name"] = result.into();
        look(&conn, Some(&store_with(vec![combo])), &id).unwrap()
    };
    let nothing = with("A nice hat");
    assert_eq!((nothing.bracket.number(), nothing.combos_known), (2, true));
    assert_eq!(nothing.found, []);
    let infinite = with("Infinite hats");
    assert_eq!(
        titles(&infinite),
        (vec![("1 two-card combo".to_string(), 4)], 4)
    );
    let mut names: Vec<&str> = infinite.found[0].what[0].split(" + ").collect();
    names.sort();
    assert_eq!(names, ["Goblin Guide", "Krenko, Mob Boss"]);
}

#[test]
fn combos_can_deny_lands() {
    let conn = catalog();
    let id = create_deck(&conn, "Deck", Some("commander")).unwrap().id;
    for card in ["krenko", "guide"] {
        add_card(&conn, &id, &Slot::new(Board::Main, card), 1).unwrap();
    }
    let mut denial = combo("denial", 2, &["o-krenko", "o-guide"]);
    denial["produces"][2]["feature"]["name"] = "Mass Land Denial".into();
    let mut infinite = combo("infinite", 1, &["o-krenko", "o-guide"]);
    infinite["produces"][2]["feature"]["name"] = "Infinite hats".into();
    let store = store_with(vec![denial, infinite]);

    let estimate = look(&conn, Some(&store), &id).unwrap();
    let combos = ("2 two-card combos".to_string(), 4);
    let source = ("1 source of mass land denial".to_string(), 5);
    assert_eq!(titles(&estimate), (vec![combos, source], 5));
    assert_eq!(estimate.found[1].what, [estimate.found[0].what[0].clone()]);
    assert_eq!(
        estimate.too_much_for(Bracket::HighPower),
        ["1 source of mass land denial (none allowed)"]
    );

    // One of its cards does so by itself.
    set(&conn, "guide", "name", "Armageddon");
    let estimate = look(&conn, Some(&store), &id).unwrap();
    assert_eq!(estimate.found[1].count, 1);
    assert_eq!(estimate.found[1].what, ["Armageddon"]);
}

#[test]
fn tells_who_takes_an_extra_turn() {
    for text in [
        "Take an extra turn after this one.",
        "Target player takes two extra turns after this one.",
        "−10: Take two extra turns after this one.",
        "For each time vote, take an extra turn after this one.",
        "The player who exiled the card with the greatest mana value takes an extra turn after \
         this one.",
        // Both.
        "If a player would begin an extra turn, that player skips that turn instead.\nIf this \
         would be put into a graveyard, instead exile it and take an extra turn after this one.",
    ] {
        assert!(gives_extra_turn(text), "{text}");
    }
    for text in [
        "Flying",
        "extra turn",
        "If an opponent would begin an extra turn, that player skips that turn instead.",
        "Target opponent takes an extra turn after this one.",
        "After that turn, that player takes an extra turn.",
        "If you do, they take an extra turn after this one.",
        "Gift an extra turn",
        "Medomai can't attack during extra turns.",
        "It can't cause you to take extra turns.",
    ] {
        assert!(!gives_extra_turn(text), "{text}");
    }
}

#[test]
fn the_lists_are_in_order() {
    for list in [&FAST_MANA[..], &LAND_DENIAL] {
        assert!(list.is_sorted_by(|a, b| a < b));
    }
}

/// When Wizards changes the brackets, this says what the lists here lack:
/// `cargo test -p scrollrack-core -- --ignored --nocapture the_catalog_has`
#[test]
#[ignore = "needs the real catalog"]
fn the_catalog_has_the_listed_cards() {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../data/scrollrack.sqlite");
    let conn = crate::db::open_read_only(path).unwrap();
    let names = |sql: &str| -> BTreeSet<String> {
        let mut stmt = conn.prepare(sql).unwrap();
        let names = stmt.query_map([], |r| r.get::<_, String>(0)).unwrap();
        names.map(|n| front(&n.unwrap()).to_string()).collect()
    };
    let all = names("SELECT DISTINCT name FROM cards");
    let game_changers = names("SELECT DISTINCT name FROM cards WHERE game_changer");
    println!("game changers: {game_changers:#?}");
    for card in LAND_DENIAL {
        assert!(all.contains(card), "{card}");
    }
    for card in FAST_MANA {
        assert!(game_changers.contains(card), "{card}");
    }
}

#[test]
fn what_is_too_much_for_a_picked_bracket() {
    let conn = catalog();
    let id = create_deck(&conn, "Deck", Some("commander")).unwrap().id;
    let add = |card, n| {
        add_card(&conn, &id, &Slot::new(Board::Main, card), n).unwrap();
        look(&conn, None, &id).unwrap()
    };
    let none: [&str; 0] = [];
    // The estimate is never Exhibition, which is no reason not to pick it.
    let estimate = add("guide", 1);
    assert_eq!(estimate.bracket, Bracket::Battlecruiser);
    for bracket in Bracket::ALL {
        assert_eq!(estimate.too_much_for(bracket), none, "{bracket:?}");
    }

    set(&conn, "cs", "game_changer", "1");
    set(&conn, "cs", "name", "Mox Opal");
    let estimate = add("cs", 1);
    let mox = "1 permanent fast mana card (none allowed)";
    for bracket in [Bracket::Exhibition, Bracket::Battlecruiser] {
        let over = estimate.too_much_for(bracket);
        assert_eq!(over, ["1 game changer (none allowed)", mox]);
    }
    assert_eq!(estimate.too_much_for(Bracket::Clash), [mox]);
    assert_eq!(estimate.too_much_for(Bracket::HighPower), none);

    let estimate = add("cs", 3);
    assert_eq!(
        estimate.too_much_for(Bracket::Clash),
        [
            "4 game changers (up to 3 allowed)",
            "4 permanent fast mana cards (none allowed)"
        ]
    );
    assert_eq!(
        estimate.too_much_for(Bracket::HighPower),
        ["4 permanent fast mana cards (up to 3 allowed)"]
    );
    assert_eq!(estimate.too_much_for(Bracket::Unlimited), none);
}

#[test]
fn brackets_have_numbers() {
    for bracket in Bracket::ALL {
        let number = i64::from(bracket.number());
        assert_eq!(Bracket::from_number(number), Some(bracket));
        assert!(crate::sync::protocol::BRACKETS.contains(&number));
    }
    assert_eq!(Bracket::from_number(0), None);
    assert_eq!(Bracket::from_number(6), None);
}
