use super::*;
use crate::model::{Board, color};

fn found(text: &str) -> (Site, String) {
    let link = find(text).expect("a link").expect("a deck");
    (link.site, link.id)
}

#[test]
fn links_to_decks() {
    for text in [
        "https://archidekt.com/decks/7000001/is_that_sythis_anthem",
        " http://www.archidekt.com/decks/7000001/?x=1#y \n",
        "archidekt.com/decks/7000001",
        "HTTPS://Archidekt.com/decks/7000001/",
    ] {
        assert_eq!(found(text), (Site::Archidekt, "7000001".into()), "{text}");
    }
    let id = "9628efae-930c-4297-8756-4d95a34484b9";
    assert_eq!(
        found(&format!(
            "https://scryfall.com/@XieLong/decks/{}",
            id.to_uppercase()
        )),
        (Site::Scryfall, id.into())
    );
    assert_eq!(
        found("https://www.moxfield.com/decks/oEWXWHM5eEGMmopExLWRCA").0,
        Site::Closed("Moxfield")
    );
}

#[test]
fn links_to_something_else() {
    for text in [
        "https://archidekt.com/search/decks",
        "https://archidekt.com/decks/../../admin",
        "https://archidekt.com/decks/12x",
        "https://scryfall.com/card/m10/146/lightning-bolt",
        "https://example.com/decks/1",
        "https://notarchidekt.com/decks/1",
        "https://archidekt.com.example.com/decks/1",
        "ftp://archidekt.com/decks/1",
        "https://user@archidekt.com/decks/1",
    ] {
        assert!(matches!(find(text), Some(Err(Error::Unknown))), "{text}");
    }
    for text in [
        "",
        "Opt",
        "4 Lightning Bolt",
        "Fire//Ice",
        "Fire/Ice",
        "https://",
        "https://archidekt.com/decks/1\n1 Opt",
        "example.com/decks/1",
    ] {
        assert!(find(text).is_none(), "{text}");
    }
}

#[test]
fn closed_sites_say_what_to_do() {
    let link = find("moxfield.com/decks/abc").unwrap().unwrap();
    let error = fetch(&link).unwrap_err().to_string();
    assert!(error.starts_with("Moxfield doesn't let apps"), "{error}");
}

fn archidekt_card(name: &str, categories: &str, more: &str) -> String {
    format!(
        r#"{{"quantity": 2, "categories": {categories}, "deletedAt": null, {more}
            "card": {{"collectorNumber": "146", "edition": {{"editioncode": "m10"}},
                      "oracleCard": {{"name": "{name}"}}}}}}"#
    )
}

#[test]
fn archidekt() {
    let cards = [
        archidekt_card(
            "Opt",
            r#"["Card Draw", "Maybeboard"]"#,
            r#""modifier": "Normal","#,
        ),
        archidekt_card(
            "Krenko, Mob Boss",
            r#"["Commander"]"#,
            r#""modifier": "Foil","#,
        ),
        archidekt_card(
            "Duress",
            r#"["Sideboard", "Discard"]"#,
            r#""modifier": "Etched","#,
        ),
        archidekt_card("Shock", r#"["Cuts"]"#, ""),
        archidekt_card("Fire // Ice", "null", ""),
        archidekt_card("Lurrus", "[]", r#""companion": true,"#),
        archidekt_card("Gone", "[]", "").replace("null", "\"2020-01-01\""),
    ];
    let deck = read::archidekt(&format!(
        r#"{{"name": "Goblins", "deckFormat": 3, "points": 13, "cards": [{}], "categories": [
            {{"name": "Card Draw", "includedInDeck": true}},
            {{"name": "Cuts", "includedInDeck": false}}]}}"#,
        cards.join(", ")
    ))
    .unwrap();
    assert_eq!(
        deck,
        SiteDeck {
            name: Some("Goblins".into()),
            format: Some("commander"),
            text: "Commander\n2 Krenko, Mob Boss (M10) 146 *F*\n\n\
                   Companion\n2 Lurrus (M10) 146\n\n\
                   Deck\n2 Opt (M10) 146 [Card Draw]\n2 Fire // Ice (M10) 146\n\n\
                   Sideboard\n2 Duress (M10) 146 *E* [Discard]\n\n\
                   Maybeboard\n2 Shock (M10) 146 [Cuts]\n"
                .into(),
            likes: 13,
        }
    );
    let list = crate::decklist::parse(&deck.text);
    assert_eq!((list.entries.len(), list.errors.len()), (6, 0));
    let side = list.entries.iter().find(|e| e.name == "Duress").unwrap();
    assert_eq!(side.board, Board::Sideboard);
    assert_eq!(side.categories, ["Discard"]);
    assert!(read::archidekt(r#"{"error": "Deck not found."}"#).is_err());
}

#[test]
fn scryfall() {
    let deck = read::scryfall(
        r#"{"object": "deck", "name": "Cats", "format": "modern", "entries": {
            "maybeboard": [{"count": 1, "printing_specified": false, "finish": null,
                "card_digest": {"name": "Owlbear", "set": "afr", "collector_number": "198"}}],
            "commanders": [{"count": 1, "printing_specified": true, "finish": "foil",
                "card_digest": {"name": "Arahbo", "set": "c17", "collector_number": "35"}}],
            "mainboard": [
                {"count": 4, "printing_specified": false, "finish": null,
                 "card_digest": {"name": "Fire // Ice", "set": "mh2", "collector_number": "1"}},
                {"count": null, "raw_text": "", "card_digest": null}]}}"#,
    )
    .unwrap();
    assert_eq!(deck.name.as_deref(), Some("Cats"));
    assert_eq!(deck.format, Some("modern"));
    assert_eq!(
        deck.text,
        "Commander\n1 Arahbo (C17) 35 *F*\n\nDeck\n4 Fire // Ice\n\nMaybeboard\n1 Owlbear\n"
    );
}

/// `cargo test -p scrollrack-core -- --ignored real_decks` asks the sites.
#[test]
#[ignore = "needs the network"]
fn real_decks() {
    for (url, cards) in [
        ("https://archidekt.com/decks/7000001", 90),
        (
            "https://scryfall.com/@XieLong/decks/9628efae-930c-4297-8756-4d95a34484b9",
            40,
        ),
    ] {
        let deck = fetch(&find(url).unwrap().unwrap()).unwrap();
        let list = crate::decklist::parse(&deck.text);
        assert_eq!(list.errors, []);
        assert!(list.entries.len() >= cards, "{}", deck.text);
    }
    let gone = fetch(
        &find("https://archidekt.com/decks/2500000")
            .unwrap()
            .unwrap(),
    );
    assert!(matches!(gone, Err(Error::NotFound(_))));
}

#[test]
fn archidekt_lists_public_decks() {
    let json = r#"{"count": 1000, "next": null, "results": [
        {"id": 5, "name": "Elves", "size": 100, "viewCount": 12, "comments": 2, "private": false,
         "unlisted": false, "owner": {"id": 1, "username": "someone"},
         "colors": {"W": 0, "U": 0, "B": 3, "R": 0, "G": 43},
         "tags": [{"id": 1, "tag": 3, "name": "Elves"}, {"id": 2, "tag": 4, "name": "Big Mana"}]},
        {"id": 6, "name": "Draft", "size": 100, "viewCount": 1, "private": false,
         "unlisted": true, "owner": {"id": 1, "username": "someone"}},
        {"id": 7, "name": "Empty", "size": null, "owner": {"username": "other"}}]}"#;
    let found = read::archidekt_search(json).unwrap();
    assert_eq!(
        (found
            .iter()
            .map(|d| (d.id, d.owner.as_str(), d.views, d.size)))
        .collect::<Vec<_>>(),
        [(5, "someone", 12, 100), (7, "other", 0, 0)]
    );
    assert_eq!(found[0].comments, 2);
    assert_eq!(found[0].colors, color::B | color::G);
    assert_eq!(found[0].tags, ["Elves", "Big Mana"]);
    assert_eq!((found[1].colors, found[1].tags.len()), (color::ALL, 0));
    // What it says of a card it doesn't know.
    let none = r#"{"count": -1, "next": null, "results": [], "message": "No card name"}"#;
    assert_eq!(read::archidekt_search(none).unwrap(), []);
    assert!(read::archidekt_search("error code: 1015").is_err());
}
