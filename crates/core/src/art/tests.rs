use rusqlite::Connection;

use super::*;
use crate::collection::{self, Slot};
use crate::decks;
use crate::decks::tests::catalog;
use crate::model::Board;

/// The decks' test catalog, with art for every printing but `cs`.
fn with_art() -> Connection {
    let conn = catalog();
    conn.execute_batch(
        "DELETE FROM card_images;
         INSERT INTO card_images (card_id, art_crop)
         SELECT id, 'art:' || id FROM cards WHERE id != 'cs';
         UPDATE cards SET artist = 'Christopher Moeller' WHERE id = 'bolt-m10';",
    )
    .unwrap();
    conn
}

fn ids(art: &[Art]) -> Vec<&str> {
    art.iter().map(|a| a.card_id.as_str()).collect()
}

#[test]
fn art_is_found_by_printing() {
    let conn = with_art();
    let bolt = Art {
        card_id: "bolt-m10".into(),
        name: "Lightning Bolt".into(),
        artist: Some("Christopher Moeller".into()),
        url: "art:bolt-m10".into(),
    };
    assert_eq!(get(&conn, "bolt-m10").unwrap(), Some(bolt));
    // Not in the catalog, or without art there.
    for id in ["nope", "cs"] {
        assert_eq!(get(&conn, id).unwrap(), None);
    }
}

#[test]
fn art_is_searched_by_illustration() {
    let conn = with_art();
    conn.execute_batch("UPDATE cards SET illustration_id = id")
        .unwrap();
    let mut found = find(&conn, "bolt", None, 10).unwrap();
    found.sort_by(|a, b| a.card_id.cmp(&b.card_id));
    assert_eq!(ids(&found), ["bolt-2xm", "bolt-m10"]);
    // Every term still counts, and an `or` stays whole.
    assert_eq!(
        ids(&find(&conn, "bolt (set:m10 or set:zzz)", None, 10).unwrap()),
        ["bolt-m10"]
    );
    assert_eq!(find(&conn, "bolt or bolt", None, 1).unwrap().len(), 1);
    assert!(find(&conn, "Counterspell", None, 10).unwrap().is_empty());
    assert!(matches!(
        find(&conn, "cmc>", None, 10),
        Err(Error::Search(search::Error::Parse(_)))
    ));

    conn.execute_batch("UPDATE cards SET illustration_id = 'same'")
        .unwrap();
    assert_eq!(find(&conn, "bolt", None, 10).unwrap().len(), 1);
}

#[test]
fn own_cards_are_suggested() {
    let conn = with_art();
    assert!(find(&conn, " ", None, 10).unwrap().is_empty());
    collection::add(&conn, &Slot::new("bolt-2xm"), 1).unwrap();
    let deck = decks::create_deck(&conn, "Burn", None).unwrap().id;
    decks::add_card(&conn, &deck, &decks::Slot::new(Board::Main, "bolt-m10"), 4).unwrap();
    assert_eq!(
        ids(&find(&conn, "", None, 10).unwrap()),
        ["bolt-m10", "bolt-2xm"]
    );
    assert_eq!(find(&conn, "", None, 1).unwrap().len(), 1);

    // Of one deck.
    assert_eq!(
        ids(&find(&conn, "", Some(&deck), 10).unwrap()),
        ["bolt-m10"]
    );
    assert!(find(&conn, "", Some("nope"), 10).unwrap().is_empty());

    decks::delete_deck(&conn, &deck).unwrap();
    assert_eq!(ids(&find(&conn, "", None, 10).unwrap()), ["bolt-2xm"]);
    collection::add(&conn, &Slot::new("bolt-2xm"), -1).unwrap();
    assert!(find(&conn, "", None, 10).unwrap().is_empty());
}
