use std::io::{Cursor, Write as _};

use rusqlite::Connection;
use serde_json::{Value, json};

use super::*;
use crate::decks::tests::catalog;
use crate::decks::{self, Slot, add_card, create_deck};

/// A file with these combos, and the tag it comes with.
struct Site(Vec<Value>, &'static str);

impl Site {
    fn json(&self) -> Vec<u8> {
        let file = json!({
            "timestamp": "2026-12-26T12:11:20.481369+00:00",
            "version": "7.7.3",
            "variants": self.0,
            "aliases": [{"id": "1-2"}],
        });
        serde_json::to_vec(&file).unwrap()
    }
}

impl Source for Site {
    fn get(&self, etag: Option<&str>) -> Result<Option<Download>, Error> {
        Ok((etag != Some(self.1)).then(|| Download {
            etag: Some(self.1.into()),
            body: Box::new(Cursor::new(self.json())),
        }))
    }
}

/// A combo of these cards, by Oracle id; those with a `*` have to be the
/// commander.
pub(crate) fn combo(id: &str, popularity: u32, cards: &[&str]) -> Value {
    let uses: Vec<Value> = (cards.iter())
        .map(|card| {
            json!({
                "card": {"oracleId": card.trim_end_matches('*'), "name": card, "faces": 1},
                "mustBeCommander": card.ends_with('*'),
                "quantity": 1,
            })
        })
        .collect();
    json!({
        "id": id,
        "uses": uses,
        "requires": [],
        "produces": [
            {"feature": {"name": "A step", "status": "H"}},
            {"feature": {"name": "Depends", "status": "C"}},
            {"feature": {"name": format!("Result of {id}"), "status": "S"}},
        ],
        "identity": "R",
        "manaNeeded": "{1}{R}",
        "easyPrerequisites": "",
        "notablePrerequisites": "One thing.\nAnother.",
        "description": "First.\n\nThen.",
        "popularity": popularity,
        "legalities": {"commander": true, "modern": false, "standardBrawl": false},
    })
}

fn needing(mut combo: Value, id: i64, name: &str, query: Option<&str>) -> Value {
    combo["requires"].as_array_mut().unwrap().push(json!({
        "template": {"id": id, "name": name, "scryfallQuery": query},
        "mustBeCommander": false,
        "quantity": 1,
    }));
    combo
}

pub(crate) fn store_with(combos: Vec<Value>) -> Store {
    let mut store = Store::open(":memory:".as_ref()).unwrap();
    assert!(update(&mut store, &Site(combos, "a"), |_| ()).unwrap());
    store
}

/// A deck led by Krenko with a Goblin Guide, and a Lightning Bolt on the side.
fn deck(conn: &Connection, format: Option<&str>) -> String {
    let id = create_deck(conn, "Goblins", format).unwrap().id;
    for (board, card) in [
        (Board::Commander, "krenko"),
        (Board::Main, "guide"),
        (Board::Sideboard, "bolt-m10"),
    ] {
        add_card(conn, &id, &Slot::new(board, card), 1).unwrap();
    }
    conn.execute_batch("UPDATE cards SET color_identity = colors")
        .unwrap();
    id
}

fn look(conn: &Connection, store: &Store, id: &str) -> Found {
    find(conn, store, &decks::deck(conn, id).unwrap().unwrap()).unwrap()
}

fn ids(combos: &[Combo]) -> Vec<&str> {
    combos.iter().map(|c| c.id.as_str()).collect()
}

fn lacks(found: &Found) -> Vec<(&str, u32)> {
    (found.near.iter())
        .map(|n| (n.lack.name(), n.total))
        .collect()
}

#[test]
fn combos_in_a_deck_and_one_card_away() {
    let conn = catalog();
    let id = deck(&conn, Some("commander"));
    let store = store_with(vec![
        combo("rare", 1, &["o-krenko", "o-guide"]),
        combo("known", 9, &["o-krenko*", "o-guide"]),
        combo("bolt", 5, &["o-krenko", "o-bolt"]),
        combo("bolt too", 7, &["o-guide", "o-bolt"]),
        // Two cards away, not in the catalog, and led by someone else.
        combo("far", 9, &["o-guide", "o-bolt", "o-new"]),
        combo("new", 9, &["o-guide", "o-new"]),
        combo("led", 9, &["o-krenko", "o-guide*"]),
        combo("led by the bolt", 9, &["o-guide", "o-bolt*"]),
    ]);
    collection::add(&conn, &collection::Slot::new("bolt-2xm"), 3).unwrap();

    let found = look(&conn, &store, &id);
    assert_eq!(ids(&found.included), ["known", "rare"]);
    let combo = &found.included[0];
    assert_eq!(combo.cards.len(), 2);
    assert_eq!(combo.results, ["Result of known", "Depends"]);
    assert_eq!(combo.mana, "{1}{R}");
    assert_eq!(combo.prerequisites, ["One thing.", "Another."]);
    assert_eq!(combo.steps, ["First.", "Then."]);
    assert_eq!(combo.url(), "https://commanderspellbook.com/combo/known/");

    assert_eq!(lacks(&found), [("Lightning Bolt", 2)]);
    assert_eq!(ids(&found.near[0].combos), ["bolt too", "bolt"]);
    assert!(matches!(found.near[0].lack, Lack::Card { owned: 3, .. }));
}

#[test]
fn pairs_that_decide_a_game() {
    let conn = catalog();
    let id = deck(&conn, Some("commander"));
    let list = |id| decks::deck(&conn, id).unwrap().unwrap();
    let does = |mut combo: Value, result: &str| {
        combo["produces"] = json!([{"feature": {"name": result, "status": "S"}}]);
        combo
    };
    let pair = |id, popularity| combo(id, popularity, &["o-krenko", "o-guide"]);
    let mut two = does(pair("two of one", 9), "Lock");
    two["uses"][0]["quantity"] = 2.into();
    let led = |id, cards: &[&str]| does(combo(id, 5, cards), "Win the game");
    let store = store_with(vec![
        does(pair("loop", 1), "Near-infinite mana"),
        does(pair("lock", 3), "Lock"),
        does(pair("win", 2), "Each opponent loses the game"),
        does(pair("strong", 9), "Destroy all creatures"),
        does(pair("safe", 9), "You can't lose the game"),
        led("led", &["o-krenko*", "o-guide"]),
        led("led by another", &["o-krenko", "o-guide*"]),
        // Not two cards, or not in the deck.
        two,
        does(combo("one", 9, &["o-guide"]), "Lock"),
        does(combo("away", 9, &["o-guide", "o-bolt"]), "Lock"),
        does(combo("three", 9, &["o-guide", "o-krenko", "o-elf"]), "Lock"),
        needing(does(pair("kind", 9), "Lock"), 1, "Goblin", Some("t:goblin")),
    ]);
    let found = pairs(&store, &list(&id)).unwrap();
    assert_eq!(ids(&found), ["led", "lock", "win", "loop"]);
    assert_eq!(found[0].cards.len(), 2);

    let empty = create_deck(&conn, "Empty", None).unwrap().id;
    assert_eq!(pairs(&store, &list(&empty)).unwrap(), []);
}

#[test]
fn near_combos_fit_the_deck() {
    let conn = catalog();
    let mut blue = combo("blue", 1, &["o-guide", "o-bolt"]);
    blue["identity"] = "UR".into();
    let store = store_with(vec![blue, combo("red", 1, &["o-guide", "o-bolt"])]);
    let near = |format| {
        let id = deck(&conn, format);
        look(&conn, &store, &id).near.first().map(|n| n.total)
    };
    assert_eq!(near(Some("commander")), Some(1), "not the blue one");
    assert_eq!(near(None), Some(1));
    assert_eq!(near(Some("modern")), None, "not legal");
    assert_eq!(near(Some("historic")), Some(1), "not known to be illegal");
}

#[test]
fn combos_need_cards_of_a_kind() {
    let conn = catalog();
    let id = deck(&conn, Some("commander"));
    let with_guide = |id, kind, name, query| needing(combo(id, 1, &["o-guide"]), kind, name, query);
    let store = store_with(vec![
        with_guide("has", 1, "Goblin", Some("t:goblin")),
        // The guide is spoken for.
        with_guide("used", 2, "Scout", Some("t:scout")),
        with_guide("has not", 3, "Dragon", Some("t:dragon")),
        with_guide("untold", 4, "Haste Enabler", None),
        with_guide("tagged", 5, "Removal", Some("otag:removal")),
    ]);
    let found = look(&conn, &store, &id);
    assert_eq!(ids(&found.included), ["has", "untold", "tagged"]);
    assert_eq!(found.included[0].kinds, ["Goblin"]);
    assert_eq!(found.included[1].check, ["Haste Enabler"]);
    assert_eq!(found.included[2].check, ["Removal"]);
    assert_eq!(lacks(&found), [("Scout", 1), ("Dragon", 1)]);
}

#[test]
fn combos_can_need_several_copies() {
    let conn = catalog();
    let id = deck(&conn, Some("commander"));
    let two = |mut combo: Value| {
        combo["uses"][0]["quantity"] = 2.into();
        combo
    };
    let kinds = |id, n: u32, query| {
        let mut combo = needing(combo(id, 1, &["o-guide"]), 1, "Scout", Some(query));
        combo["requires"][0]["quantity"] = n.into();
        combo
    };
    let look = |combo| {
        let found = look(&conn, &store_with(vec![combo]), &id);
        let near: Vec<String> = (found.near.iter())
            .map(|n| n.lack.name().to_string())
            .collect();
        (found.included.len(), near)
    };
    let none = || Vec::<String>::new();
    let guides = || two(combo("guides", 1, &["o-guide", "o-krenko"]));
    let bolts = || two(combo("bolts", 1, &["o-bolt", "o-krenko"]));

    assert_eq!(look(guides()), (0, vec!["Goblin Guide".into()]));
    assert_eq!(look(bolts()), (0, none()), "two away");
    // The only one is used by name.
    assert_eq!(look(kinds("one", 1, "t:scout")), (0, vec!["Scout".into()]));
    assert_eq!(look(kinds("two", 2, "t:scout")), (0, none()), "two away");

    add_card(&conn, &id, &Slot::new(Board::Main, "guide"), 1).unwrap();
    assert_eq!(look(guides()), (1, none()));
    assert_eq!(look(kinds("one", 1, "t:scout")), (1, none()), "the other");
    assert_eq!(look(kinds("two", 2, "t:scout")), (0, vec!["Scout".into()]));
    assert_eq!(look(kinds("three", 3, "t:scout")), (0, none()));
}

#[test]
fn combos_can_lack_their_only_named_card() {
    let conn = catalog();
    let id = deck(&conn, Some("commander"));
    let with_bolt = |id, kind, name, query| needing(combo(id, 1, &["o-bolt"]), kind, name, query);
    let mut two = combo("two", 1, &["o-guide"]);
    two["uses"][0]["quantity"] = 2.into();
    let store = store_with(vec![
        with_bolt("has", 1, "Goblin", Some("t:goblin")),
        two,
        // Two cards away, and with nothing that's known to be in the deck.
        with_bolt("has not", 2, "Dragon", Some("t:dragon")),
        with_bolt("untold", 3, "Haste Enabler", None),
        combo("alone", 1, &["o-bolt"]),
        needing(
            combo("led", 1, &["o-guide*"]),
            1,
            "Goblin",
            Some("t:goblin"),
        ),
    ]);
    let found = look(&conn, &store, &id);
    assert_eq!(ids(&found.included), [""; 0]);
    assert_eq!(lacks(&found), [("Lightning Bolt", 1), ("Goblin Guide", 1)]);
    assert_eq!(ids(&found.near[0].combos), ["has"]);
    assert_eq!(found.near[0].combos[0].kinds, ["Goblin"]);
}

#[test]
fn a_snapshot_stays_as_it_is_during_an_update() {
    let path = std::env::temp_dir().join(format!("scrollrack-combos-{}", uuid::Uuid::now_v7()));
    let first = Site(vec![combo("one", 1, &["o-guide"])], "a");
    let mut writer = Store::open(&path).unwrap();
    update(&mut writer, &first, |_| ()).unwrap();
    // It would wait for the reader before it cleans up.
    (writer.connection().busy_timeout(std::time::Duration::ZERO)).unwrap();

    let reader = Store::open(&path).unwrap();
    let key = || reader.text(1).unwrap().key;
    let snapshot = reader.snapshot().unwrap();
    assert_eq!(key(), "one");
    let second = needing(combo("two", 1, &["o-bolt"]), 1, "Goblin", None);
    update(&mut writer, &Site(vec![second], "b"), |_| ()).unwrap();
    assert_eq!(key(), "one");
    assert!(reader.kinds().unwrap().is_empty());
    assert!(reader.needs(1).unwrap().is_empty());
    drop(snapshot);
    assert_eq!(key(), "two");

    drop((reader, writer));
    for end in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(format!("{}{end}", path.display()));
    }
}

#[test]
fn an_empty_deck_has_none() {
    let conn = catalog();
    let id = create_deck(&conn, "Empty", None).unwrap().id;
    let store = store_with(vec![combo("one", 1, &["o-guide"])]);
    assert_eq!(look(&conn, &store, &id), Found::default());
}

#[test]
fn an_update_replaces_everything_or_nothing() {
    let mut store = Store::open(":memory:".as_ref()).unwrap();
    assert_eq!(store.info().unwrap(), None);
    let first = Site(vec![combo("one", 1, &["o-guide"])], "a");
    assert!(update(&mut store, &first, |_| ()).unwrap());
    let info = store.info().unwrap().unwrap();
    assert_eq!((info.combos, info.made.as_deref()), (1, Some("2026-12-26")));
    assert!(!update(&mut store, &first, |_| ()).unwrap(), "nothing new");
    let info = store.info().unwrap().unwrap();

    // Broken off, not what it should be, and empty.
    struct Bytes(Vec<u8>);
    impl Source for Bytes {
        fn get(&self, _: Option<&str>) -> Result<Option<Download>, Error> {
            Ok(Some(Download {
                etag: Some("b".into()),
                body: Box::new(Cursor::new(self.0.clone())),
            }))
        }
    }
    let two = Site(
        vec![combo("one", 1, &["o-guide"]), combo("two", 1, &["o-bolt"])],
        "b",
    );
    let mut broken = two.json();
    broken.truncate(broken.len() / 2);
    for bytes in [broken, b"<html>".to_vec(), b"{}".to_vec()] {
        assert!(update(&mut store, &Bytes(bytes), |_| ()).is_err());
        assert_eq!(store.info().unwrap().as_ref(), Some(&info));
    }
    assert!(matches!(
        update(&mut store, &Bytes(b"{\"variants\": []}".to_vec()), |_| ()),
        Err(Error::Empty)
    ));

    assert!(update(&mut store, &two, |_| ()).unwrap());
    assert_eq!(store.info().unwrap().unwrap().combos, 2);
}

#[test]
fn a_file_can_be_gzipped() {
    let site = Site(vec![combo("one", 1, &["o-guide"])], "a");
    let path = std::env::temp_dir().join(format!("scrollrack-combos-{}", uuid::Uuid::now_v7()));
    let mut zip = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    zip.write_all(&site.json()).unwrap();
    let zipped = zip.finish().unwrap();
    for bytes in [site.json(), zipped] {
        std::fs::write(&path, bytes).unwrap();
        let mut store = Store::open(":memory:".as_ref()).unwrap();
        store.fill(open_file(&path).unwrap(), &mut |_| ()).unwrap();
        assert_eq!(store.info().unwrap().unwrap().combos, 1);
    }
    std::fs::remove_file(&path).unwrap();
}

#[test]
fn a_gzipped_file_can_come_in_pieces() {
    struct Bytewise(Cursor<Vec<u8>>);
    impl std::io::Read for Bytewise {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            let n = buf.len().min(1);
            self.0.read(&mut buf[..n])
        }
    }
    let mut zip = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    zip.write_all(b"{}").unwrap();
    for bytes in [zip.finish().unwrap(), b"{}".to_vec()] {
        let mut text = String::new();
        (read::unzipped(Bytewise(Cursor::new(bytes))).unwrap())
            .read_to_string(&mut text)
            .unwrap();
        assert_eq!(text, "{}");
    }
}
