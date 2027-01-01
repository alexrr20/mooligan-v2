use rusqlite::{Connection, params};

use super::*;
use crate::db;
use crate::model::color::{G, R, U};
use crate::model::format::Status;
use crate::model::{Foiling, text};

/// A minimal printing; tests fill other columns with `UPDATE`s.
fn add(
    conn: &Connection,
    id: &str,
    oracle_id: &str,
    name: &str,
    (set_code, collector_number, released_at): (&str, &str, &str),
    digital: bool,
) {
    conn.execute(
        "INSERT INTO cards (id, oracle_id, name, name_folded, lang, layout, set_code,
                            set_name, collector_number, rarity, released_at, digital)
         VALUES (?1, ?2, ?3, ?4, 'en', 'normal', ?5, ?6, ?7, 'common', ?8, ?9)",
        params![
            id,
            oracle_id,
            name,
            text::fold(name),
            set_code,
            set_code.to_uppercase(),
            collector_number,
            released_at,
            digital,
        ],
    )
    .unwrap();
}

fn add_images(conn: &Connection, id: &str, prefix: &str) {
    conn.execute(
        "INSERT INTO card_images (card_id, small, normal, large, art_crop)
         VALUES (?1, ?2 || '/small', ?2 || '/normal', ?2 || '/large', ?2 || '/art')",
        params![id, prefix],
    )
    .unwrap();
}

fn mask(formats: &[&str]) -> u32 {
    formats.iter().map(|f| format::bit(f).unwrap()).sum()
}

fn status(d: &CardDetail, f: &str) -> Status {
    d.legalities.iter().find(|(k, _)| *k == f).unwrap().1
}

#[test]
fn unknown_id_is_none() {
    let conn = db::open_in_memory().unwrap();
    assert_eq!(card(&conn, "nope").unwrap(), None);
    add(&conn, "a", "o", "Opt", ("xln", "65", "2017-09-29"), false);
    assert_eq!(card(&conn, "nope").unwrap(), None);
}

#[test]
fn normal_card() {
    let conn = db::open_in_memory().unwrap();
    add(
        &conn,
        "bolt",
        "o-bolt",
        "Lightning Bolt",
        ("m10", "146", "2009-07-17"),
        false,
    );
    conn.execute(
        "UPDATE cards SET mana_cost = '{R}', cmc = 1, type_line = 'Instant',
             oracle_text = 'Lightning Bolt deals 3 damage to any target.',
             colors = ?1, color_identity = ?1, keywords = '[]', rarity = 'common',
             artist = 'Christopher Moeller', usd = 1.5, usd_foil = 12.25, eur = NULL, eur_foil = 9.5,
             tix = 0.02, finishes = '[\"nonfoil\",\"foil\"]'
         WHERE id = 'bolt'",
        [R],
    )
    .unwrap();
    add_images(&conn, "bolt", "img/bolt");

    let d = card(&conn, "bolt").unwrap().unwrap();
    let expected = CardDetail {
        id: "bolt".into(),
        oracle_id: Some("o-bolt".into()),
        name: "Lightning Bolt".into(),
        layout: "normal".into(),
        mana_cost: Some("{R}".into()),
        cmc: 1.0,
        type_line: Some("Instant".into()),
        oracle_text: Some("Lightning Bolt deals 3 damage to any target.".into()),
        power: None,
        toughness: None,
        loyalty: None,
        defense: None,
        colors: R,
        color_identity: R,
        keywords: vec![],
        set_code: "m10".into(),
        set_name: "M10".into(),
        collector_number: "146".into(),
        rarity: "common".into(),
        released_at: "2009-07-17".into(),
        artist: Some("Christopher Moeller".into()),
        digital: false,
        finishes: vec![Finish::Nonfoil, Finish::Foil],
        prices: Prices {
            usd: Some(1.5),
            usd_foil: Some(12.25),
            eur: None,
            eur_foil: Some(9.5),
            tix: Some(0.02),
        },
        legalities: format::ALL.iter().map(|&f| (f, Status::NotLegal)).collect(),
        game_changer: false,
        foiling: Foiling::Traditional,
        images: ImageUris {
            small: Some("img/bolt/small".into()),
            normal: Some("img/bolt/normal".into()),
            large: Some("img/bolt/large".into()),
            art_crop: Some("img/bolt/art".into()),
        },
        faces: vec![],
    };
    assert_eq!(d, expected);
}

#[test]
fn transform_dfc_has_ordered_faces_with_images() {
    let conn = db::open_in_memory().unwrap();
    add(
        &conn,
        "delver",
        "o-delver",
        "Delver of Secrets // Insectile Aberration",
        ("isd", "51", "2011-09-30"),
        false,
    );
    conn.execute(
        "UPDATE cards SET layout = 'transform', mana_cost = '{U}', cmc = 1,
             type_line = 'Creature — Human Wizard // Creature — Human Insect',
             power = '1', toughness = '1', colors = ?1, color_identity = ?1
         WHERE id = 'delver'",
        [U],
    )
    .unwrap();
    add_images(&conn, "delver", "img/delver-front");
    // Insert the back face first: order must come from face_index.
    let face = "INSERT INTO card_faces (card_id, face_index, name, name_folded, mana_cost,
                    type_line, oracle_text, power, toughness, colors,
                    image_normal, image_large, image_art_crop)
                VALUES ('delver', ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)";
    conn.execute(
        face,
        params![
            1,
            "Insectile Aberration",
            "insectile aberration",
            "",
            "Creature — Human Insect",
            "Flying",
            "3",
            "2",
            U,
            "back/normal",
            "back/large",
            "back/art",
        ],
    )
    .unwrap();
    conn.execute(
        face,
        params![
            0,
            "Delver of Secrets",
            "delver of secrets",
            "{U}",
            "Creature — Human Wizard",
            "At the beginning of your upkeep, look at the top card of your library.",
            "1",
            "1",
            U,
            "front/normal",
            "front/large",
            "front/art",
        ],
    )
    .unwrap();

    let d = card(&conn, "delver").unwrap().unwrap();
    assert_eq!(d.layout, "transform");
    assert_eq!(d.images.normal.as_deref(), Some("img/delver-front/normal"));
    assert_eq!(d.faces.len(), 2);
    let [front, back] = &d.faces[..] else {
        unreachable!()
    };
    assert_eq!(front.name, "Delver of Secrets");
    assert_eq!(front.mana_cost.as_deref(), Some("{U}"));
    assert_eq!(front.power.as_deref(), Some("1"));
    assert_eq!(front.image_normal.as_deref(), Some("front/normal"));
    assert_eq!(front.image_large.as_deref(), Some("front/large"));
    assert_eq!(front.image_art_crop.as_deref(), Some("front/art"));
    assert_eq!(
        back,
        &CardFace {
            name: "Insectile Aberration".into(),
            mana_cost: Some("".into()),
            type_line: Some("Creature — Human Insect".into()),
            oracle_text: Some("Flying".into()),
            power: Some("3".into()),
            toughness: Some("2".into()),
            loyalty: None,
            defense: None,
            colors: U,
            image_normal: Some("back/normal".into()),
            image_large: Some("back/large".into()),
            image_art_crop: Some("back/art".into()),
        }
    );
}

#[test]
fn card_without_images_row() {
    let conn = db::open_in_memory().unwrap();
    add(
        &conn,
        "x",
        "o-x",
        "Imageless",
        ("tst", "1", "2020-01-01"),
        true,
    );
    let d = card(&conn, "x").unwrap().unwrap();
    assert_eq!(d.images, ImageUris::default());
    assert!(d.digital);
    assert!(d.faces.is_empty());
}

#[test]
fn legalities_cover_all_formats_in_order() {
    let conn = db::open_in_memory().unwrap();
    add(
        &conn,
        "lotus",
        "o-lotus",
        "Black Lotus",
        ("lea", "232", "1993-08-05"),
        false,
    );
    conn.execute(
        "UPDATE cards SET legal_formats = ?1, banned_formats = ?2, restricted_formats = ?3
         WHERE id = 'lotus'",
        params![
            mask(&["commander", "oldschool"]),
            mask(&["legacy", "commander"]),
            mask(&["vintage"]),
        ],
    )
    .unwrap();

    let d = card(&conn, "lotus").unwrap().unwrap();
    let keys: Vec<_> = d.legalities.iter().map(|(k, _)| *k).collect();
    assert_eq!(keys, format::ALL);
    assert_eq!(status(&d, "vintage"), Status::Restricted);
    assert_eq!(status(&d, "legacy"), Status::Banned);
    assert_eq!(status(&d, "oldschool"), Status::Legal);
    // Banned wins over legal if both bits are set.
    assert_eq!(status(&d, "commander"), Status::Banned);
    assert_eq!(status(&d, "modern"), Status::NotLegal);
    // The last format (highest bit) decodes too.
    let last = format::ALL.last().unwrap();
    conn.execute(
        "UPDATE cards SET legal_formats = ?1 WHERE id = 'lotus'",
        [mask(&[last])],
    )
    .unwrap();
    let d = card(&conn, "lotus").unwrap().unwrap();
    assert_eq!(status(&d, last), Status::Legal);
}

#[test]
fn keywords_are_decoded() {
    let conn = db::open_in_memory().unwrap();
    add(
        &conn,
        "k",
        "o-k",
        "Keyworded",
        ("tst", "1", "2020-01-01"),
        false,
    );
    conn.execute(
        r#"UPDATE cards SET keywords = '["Flying","First strike","Ward"]', colors = ?1
           WHERE id = 'k'"#,
        [G],
    )
    .unwrap();
    let d = card(&conn, "k").unwrap().unwrap();
    assert_eq!(d.keywords, ["Flying", "First strike", "Ward"]);
    assert_eq!(d.colors, G);

    conn.execute("UPDATE cards SET keywords = 'nope' WHERE id = 'k'", [])
        .unwrap();
    assert!(matches!(
        card(&conn, "k"),
        Err(Error::Keywords { ref id, .. }) if id == "k"
    ));
}

#[test]
fn printings_order() {
    let conn = db::open_in_memory().unwrap();
    let o = "o-bolt";
    add(
        &conn,
        "lea",
        o,
        "Lightning Bolt",
        ("lea", "161", "1993-08-05"),
        false,
    );
    add(
        &conn,
        "m10",
        o,
        "Lightning Bolt",
        ("m10", "146", "2009-07-17"),
        false,
    );
    // Same date: paper before digital (even though "a25" < "prm" < "zzz"),
    // then set, then collector number numerically, then as text.
    add(
        &conn,
        "dig",
        o,
        "Lightning Bolt",
        ("a25", "141", "2018-03-16"),
        true,
    );
    add(
        &conn,
        "z",
        o,
        "Lightning Bolt",
        ("zzz", "1", "2018-03-16"),
        false,
    );
    add(
        &conn,
        "p10a",
        o,
        "Lightning Bolt",
        ("prm", "10a", "2018-03-16"),
        false,
    );
    add(
        &conn,
        "p9",
        o,
        "Lightning Bolt",
        ("prm", "9", "2018-03-16"),
        false,
    );
    add(
        &conn,
        "p10",
        o,
        "Lightning Bolt",
        ("prm", "10", "2018-03-16"),
        false,
    );
    add(
        &conn,
        "p100",
        o,
        "Lightning Bolt",
        ("prm", "100", "2018-03-16"),
        false,
    );
    add(
        &conn,
        "other",
        "o-other",
        "Shock",
        ("m19", "156", "2018-07-13"),
        false,
    );
    add_images(&conn, "m10", "img/m10");

    let p = printings(&conn, o).unwrap();
    let ids: Vec<_> = p.iter().map(|c| c.id.as_str()).collect();
    assert_eq!(ids, ["p9", "p10", "p10a", "p100", "z", "dig", "m10", "lea"]);
    let m10 = p.iter().find(|c| c.id == "m10").unwrap();
    assert_eq!(
        m10,
        &CardSummary {
            id: "m10".into(),
            oracle_id: Some(o.into()),
            name: "Lightning Bolt".into(),
            mana_cost: None,
            type_line: None,
            set_code: "m10".into(),
            collector_number: "146".into(),
            rarity: "common".into(),
            set_name: "M10".into(),
            released_at: "2009-07-17".into(),
            prices: Prices::default(),
            image_normal: Some("img/m10/normal".into()),
            game_changer: false,
            foiling: Foiling::Traditional,
        }
    );
    assert!(
        p.iter()
            .filter(|c| c.id != "m10")
            .all(|c| c.image_normal.is_none())
    );

    assert!(printings(&conn, "unknown").unwrap().is_empty());
}
