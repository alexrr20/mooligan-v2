//! Import tests against a small hand-written fixture modelled on real
//! Scryfall objects (one per tricky layout).

use std::io::Write;
use std::path::{Path, PathBuf};

use rusqlite::{Connection, OptionalExtension, types::Value};

use super::*;
use crate::db;
use crate::model::color::{B, G, R, U, W};
use crate::model::format;

const FIXTURE_STATS: ImportStats = ImportStats {
    cards: 9,
    faces: 12,
    images: 8,
    unknown_formats: 3,
};

fn fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/scryfall_sample.json")
}

fn imported() -> Connection {
    let mut conn = db::open_in_memory().unwrap();
    let stats = import_file(&mut conn, &fixture()).unwrap();
    assert_eq!(stats, FIXTURE_STATS);
    conn
}

/// A scratch file path unique to this test process.
fn temp_path(name: &str) -> PathBuf {
    std::env::temp_dir().join(format!("scrollrack-catalog-{}-{name}", std::process::id()))
}

fn card_id(id_suffix: u8) -> String {
    format!("00000000-0000-0000-0000-{id_suffix:012}")
}

/// Bitmask of the given format keys.
fn formats(keys: &[&str]) -> u32 {
    keys.iter()
        .map(|k| format::bit(k).unwrap())
        .fold(0, |a, b| a | b)
}

fn meta(conn: &Connection, key: &str) -> Option<String> {
    conn.query_row("SELECT value FROM meta WHERE key = ?1", [key], |r| r.get(0))
        .optional()
        .unwrap()
}

#[derive(Debug, PartialEq)]
struct CardRow {
    oracle_id: Option<String>,
    name: String,
    name_folded: String,
    lang: String,
    layout: String,
    mana_cost: Option<String>,
    cmc: f64,
    type_line: Option<String>,
    oracle_text: Option<String>,
    power: Option<String>,
    toughness: Option<String>,
    defense: Option<String>,
    colors: u8,
    color_identity: u8,
    keywords: String,
    legal: u32,
    banned: u32,
    restricted: u32,
    set_code: String,
    digital: bool,
    usd: Option<f64>,
    usd_foil: Option<f64>,
    eur: Option<f64>,
    eur_foil: Option<f64>,
    tix: Option<f64>,
    edhrec_rank: Option<i64>,
}

fn card(conn: &Connection, id_suffix: u8) -> CardRow {
    conn.query_row(
        "SELECT oracle_id, name, name_folded, lang, layout, mana_cost, cmc, type_line,
                oracle_text, power, toughness, defense, colors, color_identity, keywords,
                legal_formats, banned_formats, restricted_formats, set_code,
                digital, usd, usd_foil, eur, tix, edhrec_rank, eur_foil
         FROM cards WHERE id = ?1",
        [card_id(id_suffix)],
        |r| {
            Ok(CardRow {
                oracle_id: r.get(0)?,
                name: r.get(1)?,
                name_folded: r.get(2)?,
                lang: r.get(3)?,
                layout: r.get(4)?,
                mana_cost: r.get(5)?,
                cmc: r.get(6)?,
                type_line: r.get(7)?,
                oracle_text: r.get(8)?,
                power: r.get(9)?,
                toughness: r.get(10)?,
                defense: r.get(11)?,
                colors: r.get(12)?,
                color_identity: r.get(13)?,
                keywords: r.get(14)?,
                legal: r.get(15)?,
                banned: r.get(16)?,
                restricted: r.get(17)?,
                set_code: r.get(18)?,
                digital: r.get(19)?,
                usd: r.get(20)?,
                usd_foil: r.get(21)?,
                eur: r.get(22)?,
                tix: r.get(23)?,
                edhrec_rank: r.get(24)?,
                eur_foil: r.get(25)?,
            })
        },
    )
    .unwrap()
}

/// A `card_images` row: (small, normal, large, art_crop).
type ImageRow = (
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
);

/// The card's `card_images` row, `None` if absent.
fn images(conn: &Connection, id_suffix: u8) -> Option<ImageRow> {
    conn.query_row(
        "SELECT small, normal, large, art_crop FROM card_images WHERE card_id = ?1",
        [card_id(id_suffix)],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
    )
    .optional()
    .unwrap()
}

/// The `card_images.normal` URL, `None` if there is no row.
fn image_normal(conn: &Connection, id_suffix: u8) -> Option<String> {
    images(conn, id_suffix).and_then(|i| i.1)
}

#[derive(Debug, PartialEq)]
struct FaceRow {
    name: String,
    name_folded: String,
    mana_cost: Option<String>,
    type_line: Option<String>,
    power: Option<String>,
    toughness: Option<String>,
    defense: Option<String>,
    colors: u8,
    image_normal: Option<String>,
    image_large: Option<String>,
}

fn faces(conn: &Connection, id_suffix: u8) -> Vec<FaceRow> {
    let mut stmt = conn
        .prepare(
            "SELECT face_index, name, name_folded, mana_cost, type_line, power, toughness,
                    defense, colors, image_normal, image_large
             FROM card_faces WHERE card_id = ?1 ORDER BY face_index",
        )
        .unwrap();
    stmt.query_map([card_id(id_suffix)], |r| {
        Ok((
            r.get::<_, usize>(0)?,
            FaceRow {
                name: r.get(1)?,
                name_folded: r.get(2)?,
                mana_cost: r.get(3)?,
                type_line: r.get(4)?,
                power: r.get(5)?,
                toughness: r.get(6)?,
                defense: r.get(7)?,
                colors: r.get(8)?,
                image_normal: r.get(9)?,
                image_large: r.get(10)?,
            },
        ))
    })
    .unwrap()
    .enumerate()
    .map(|(i, row)| {
        let (index, face) = row.unwrap();
        assert_eq!(index, i, "face indexes are contiguous from 0");
        face
    })
    .collect()
}

fn s(v: &str) -> Option<String> {
    Some(v.to_owned())
}

#[test]
fn normal_card() {
    let conn = imported();
    let c = card(&conn, 1);
    assert_eq!(c.oracle_id, s("10000000-0000-0000-0000-000000000001"));
    assert_eq!(c.name, "Lightning Bolt");
    assert_eq!(c.name_folded, "lightningbolt");
    assert_eq!(c.layout, "normal");
    assert_eq!(c.mana_cost, s("{R}"));
    assert_eq!(c.cmc, 1.0);
    assert_eq!(c.type_line, s("Instant"));
    assert_eq!(
        c.oracle_text,
        s("Lightning Bolt deals 3 damage to any target.")
    );
    assert_eq!((c.colors, c.color_identity), (R, R));
    assert_eq!(c.keywords, "[]");
    // `not_legal` sets nothing; the unknown "spellslinger" is dropped.
    assert_eq!(c.legal, formats(&["modern", "legacy", "vintage"]));
    assert_eq!((c.banned, c.restricted), (0, 0));
    assert_eq!(c.defense, None);
    assert_eq!(c.set_code, "lea");
    assert!(!c.digital);
    assert_eq!(
        (c.usd, c.usd_foil, c.eur, c.tix),
        (Some(630.0), None, Some(387.57), Some(0.02))
    );
    assert_eq!(c.eur_foil, None);
    assert_eq!(c.edhrec_rank, Some(5));
    // png and border_crop are not stored.
    assert_eq!(
        images(&conn, 1),
        Some((
            s("https://img.example/small/bolt.jpg"),
            s("https://img.example/normal/bolt.jpg"),
            s("https://img.example/large/bolt.jpg"),
            s("https://img.example/art_crop/bolt.jpg"),
        ))
    );
    assert!(faces(&conn, 1).is_empty());
}

#[test]
fn transform_dfc() {
    let conn = imported();
    let c = card(&conn, 2);
    assert_eq!(c.layout, "transform");
    // No top-level mana cost: faces joined, the back face's empty cost skipped.
    assert_eq!(c.mana_cost, s("{U}"));
    assert_eq!(c.cmc, 1.0);
    assert_eq!(
        c.type_line,
        s("Creature — Human Wizard // Creature — Human Insect")
    );
    assert_eq!(
        c.oracle_text,
        s("At the beginning of your upkeep, look at the top card of your library.\n//\nFlying")
    );
    // No top-level colors: union of the faces'.
    assert_eq!((c.colors, c.color_identity), (U, U));
    // Top-level power/toughness fall back to the front face.
    assert_eq!((c.power, c.toughness), (s("1"), s("1")));
    assert_eq!(c.keywords, r#"["Transform","Flying"]"#);
    assert_eq!(
        (c.usd, c.usd_foil, c.eur, c.tix),
        (Some(0.31), Some(2.5), None, None)
    );
    assert_eq!(c.eur_foil, Some(1.75));
    assert_eq!(c.legal, formats(&["modern"]));
    // No top-level image_uris: card_images holds the front face's.
    assert_eq!(
        images(&conn, 2),
        Some((
            s("https://img.example/small/front/delver.jpg"),
            s("https://img.example/normal/front/delver.jpg"),
            s("https://img.example/large/front/delver.jpg"),
            s("https://img.example/art_crop/front/delver.jpg"),
        ))
    );

    assert_eq!(
        faces(&conn, 2),
        vec![
            FaceRow {
                name: "Delver of Secrets".into(),
                name_folded: "delverofsecrets".into(),
                mana_cost: s("{U}"),
                type_line: s("Creature — Human Wizard"),
                power: s("1"),
                toughness: s("1"),
                defense: None,
                colors: U,
                image_normal: s("https://img.example/normal/front/delver.jpg"),
                image_large: s("https://img.example/large/front/delver.jpg"),
            },
            FaceRow {
                name: "Insectile Aberration".into(),
                name_folded: "insectileaberration".into(),
                mana_cost: s(""),
                type_line: s("Creature — Human Insect"),
                power: s("3"),
                toughness: s("2"),
                defense: None,
                colors: U,
                image_normal: s("https://img.example/normal/back/delver.jpg"),
                image_large: s("https://img.example/large/back/delver.jpg"),
            },
        ]
    );
}

#[test]
fn split_card() {
    let conn = imported();
    let c = card(&conn, 3);
    assert_eq!(c.layout, "split");
    assert_eq!(c.mana_cost, s("{1}{R} // {1}{U}"));
    assert_eq!(c.cmc, 4.0);
    assert_eq!(c.type_line, s("Instant // Instant"));
    assert_eq!(
        c.oracle_text,
        s(
            "Fire deals 2 damage divided as you choose among one or two targets.\n//\nTap target permanent.\nDraw a card."
        )
    );
    assert_eq!(c.colors, R | U);
    assert_eq!(c.edhrec_rank, None);
    assert_eq!(c.name_folded, "fireice");
    assert_eq!(
        image_normal(&conn, 3),
        s("https://img.example/normal/fireice.jpg")
    );

    let f = faces(&conn, 3);
    assert_eq!(f.len(), 2);
    assert_eq!(
        (f[0].name.as_str(), f[0].mana_cost.as_deref()),
        ("Fire", Some("{1}{R}"))
    );
    assert_eq!(
        (f[1].name.as_str(), f[1].mana_cost.as_deref()),
        ("Ice", Some("{1}{U}"))
    );
    // Scryfall gives no per-face colors here; derived from each face's cost.
    assert_eq!((f[0].colors, f[1].colors), (R, U));
    // Faces share the top-level image, so they have none of their own.
    assert!(
        f.iter()
            .all(|f| f.image_normal.is_none() && f.image_large.is_none())
    );
}

#[test]
fn adventure_card() {
    let conn = imported();
    let c = card(&conn, 4);
    assert_eq!(c.layout, "adventure");
    assert_eq!(c.mana_cost, s("{2}{R} // {1}{R}"));
    assert_eq!(c.cmc, 3.0);
    assert_eq!(c.type_line, s("Creature — Giant // Instant — Adventure"));
    assert_eq!((c.power, c.toughness), (s("4"), s("3")));
    assert_eq!(c.colors, R);
    assert_eq!(
        image_normal(&conn, 4),
        s("https://img.example/normal/bonecrusher.jpg")
    );
    assert!(
        c.oracle_text
            .unwrap()
            .contains("\n//\nDamage can't be prevented")
    );

    let f = faces(&conn, 4);
    assert_eq!(f.len(), 2);
    assert_eq!(f[0].name, "Bonecrusher Giant");
    assert_eq!((f[0].power.as_deref(), f[0].colors), (Some("4"), R));
    assert_eq!(f[1].name, "Stomp");
    assert_eq!(
        (
            f[1].type_line.as_deref(),
            f[1].power.as_deref(),
            f[1].colors
        ),
        (Some("Instant — Adventure"), None, R)
    );
}

#[test]
fn null_prices_and_missing_fields() {
    let conn = imported();
    let c = card(&conn, 5);
    assert_eq!((c.usd, c.usd_foil, c.eur, c.tix), (None, None, None, None));
    assert_eq!(c.cmc, 0.0, "missing cmc defaults to 0");
    assert_eq!((c.colors, c.color_identity), (0, 0));
    assert_eq!(c.edhrec_rank, None);
    assert_eq!(images(&conn, 5), None, "no image_uris: no card_images row");
    assert_eq!(c.lang, "ja");
    assert!(c.digital);
    let artist: Option<String> = conn
        .query_row(
            "SELECT artist FROM cards WHERE name = 'Mox Promo'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(artist, None);
}

#[test]
fn reversible_card() {
    let conn = imported();
    let c = card(&conn, 6);
    assert_eq!(c.layout, "reversible_card");
    // None of these exist at the top level of a reversible card.
    assert_eq!(
        c.oracle_id,
        s("10000000-0000-0000-0000-000000000006"),
        "from the first face"
    );
    assert_eq!(c.cmc, 3.0, "from the first face");
    assert_eq!(c.colors, W | R | G);
    assert_eq!(c.color_identity, W | R | G);
    assert_eq!(c.mana_cost, s("{R/G}{G}{G/W} // {R/G}{G}{G/W}"));
    assert_eq!(
        c.type_line,
        s("Legendary Creature — Elf Druid // Legendary Creature — Elf Druid")
    );
    assert_eq!(
        image_normal(&conn, 6),
        s("https://img.example/normal/front/jinnie.jpg")
    );
    let f = faces(&conn, 6);
    assert_eq!(f.len(), 2);
    assert_eq!(
        f[1].image_normal,
        s("https://img.example/normal/back/jinnie.jpg")
    );
}

#[test]
fn flip_card_back_face_has_card_colors() {
    let conn = imported();
    let f = faces(&conn, 7);
    assert_eq!(f[1].name, "Tok-Tok, Volcano Born");
    assert_eq!(f[1].mana_cost, s(""));
    assert_eq!(f[1].colors, R);
}

#[test]
fn meta_rows() {
    let conn = imported();
    assert_eq!(
        meta(&conn, "catalog.source_file"),
        s("scryfall_sample.json")
    );
    let at: u64 = meta(&conn, "catalog.imported_at").unwrap().parse().unwrap();
    assert!(at > 1_700_000_000);
    // Distinct and sorted; "spellslinger" appears on two cards.
    assert_eq!(
        meta(&conn, "catalog.unknown_formats"),
        s("arena_cube,spellslinger")
    );
}

#[test]
fn what_a_catalog_has() {
    let conn = imported();
    let has = info(&conn).unwrap();
    assert!(has.imported_day.unwrap() > 19_000);
    assert_eq!(has.prices_day, None);
    assert!(has.eur_foils);

    conn.execute_batch(
        "UPDATE cards SET eur_foil = NULL;
         INSERT INTO meta (key, value) VALUES ('prices.source_date', '1970-01-03');",
    )
    .unwrap();
    let has = info(&conn).unwrap();
    assert_eq!((has.prices_day, has.eur_foils), (Some(2), false));

    let empty = crate::db::open_in_memory().unwrap();
    assert_eq!(info(&empty).unwrap(), Info::default());
}

#[test]
fn reimport_replaces_catalog() {
    let mut conn = imported();
    conn.execute("UPDATE cards SET name = 'stale'", []).unwrap();
    let stats = import_file(&mut conn, &fixture()).unwrap();
    assert_eq!(stats, FIXTURE_STATS);
    for (table, expected) in [("cards", 9), ("card_faces", 12), ("card_images", 8)] {
        let n: i64 = conn
            .query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, expected, "{table}");
    }
    let stale: i64 = conn
        .query_row("SELECT count(*) FROM cards WHERE name = 'stale'", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(stale, 0);
}

#[test]
fn failed_import_keeps_previous_catalog() {
    let mut conn = imported();
    let bad = temp_path("bad.json");
    // Second card is missing required fields.
    std::fs::write(&bad, r#"[{"id":"a","name":"x","lang":"en","layout":"normal","set":"s","set_name":"S","collector_number":"1","rarity":"common","released_at":"2020-01-01"}, {"id":"b"}]"#).unwrap();
    let err = import_file(&mut conn, &bad).unwrap_err();
    std::fs::remove_file(&bad).unwrap();
    assert!(matches!(err, Error::Json(_)), "{err}");
    let n: i64 = conn
        .query_row("SELECT count(*) FROM cards", [], |r| r.get(0))
        .unwrap();
    assert_eq!(n, 9);
}

#[test]
fn rejects_non_bulk_files() {
    let mut conn = db::open_in_memory().unwrap();
    for (name, body) in [("empty.json", "  \n"), ("text.json", "hello")] {
        let p = temp_path(name);
        std::fs::write(&p, body).unwrap();
        let err = import_file(&mut conn, &p).unwrap_err();
        std::fs::remove_file(&p).unwrap();
        assert!(matches!(err, Error::Format(_)), "{err}");
    }
}

/// Every column of every row, for comparing two imports.
fn dump(conn: &Connection) -> Vec<Vec<Value>> {
    let mut out = Vec::new();
    for sql in [
        "SELECT * FROM cards ORDER BY id",
        "SELECT * FROM card_faces ORDER BY card_id, face_index",
        "SELECT * FROM card_images ORDER BY card_id",
        "SELECT * FROM meta WHERE key <> 'catalog.imported_at' AND key <> 'catalog.source_file'",
    ] {
        let mut stmt = conn.prepare(sql).unwrap();
        let cols = stmt.column_count();
        let rows = stmt
            .query_map([], |r| {
                (0..cols)
                    .map(|i| r.get::<_, Value>(i))
                    .collect::<Result<Vec<_>, _>>()
            })
            .unwrap();
        out.extend(rows.map(Result::unwrap));
    }
    out
}

/// Split a JSON array's text into one line per element, keeping each element's
/// text as is apart from raw newlines (which only occur between tokens).
fn to_json_lines(array: &str) -> String {
    let body = array
        .trim()
        .strip_prefix('[')
        .unwrap()
        .strip_suffix(']')
        .unwrap();
    let (mut out, mut depth, mut in_str, mut escaped) = (String::new(), 0, false, false);
    for ch in body.chars() {
        if in_str {
            out.push(ch);
            match (escaped, ch) {
                (true, _) => escaped = false,
                (false, '\\') => escaped = true,
                (false, '"') => in_str = false,
                _ => {}
            }
            continue;
        }
        match ch {
            '"' => in_str = true,
            '{' | '[' => depth += 1,
            '}' | ']' => depth -= 1,
            ',' if depth == 0 => {
                out.push('\n');
                continue;
            }
            '\n' | '\r' => continue,
            _ => {}
        }
        if depth > 0 || !ch.is_whitespace() {
            out.push(ch);
        }
    }
    out.push('\n');
    out
}

#[test]
fn jsonl_and_gzip_match_json_array() {
    let expected = dump(&imported());

    // Re-encode the fixture as JSON Lines, the format Scryfall serves now.
    let jsonl = to_json_lines(&std::fs::read_to_string(fixture()).unwrap());
    assert_eq!(jsonl.lines().count(), 9);

    let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    gz.write_all(jsonl.as_bytes()).unwrap();
    let gz = gz.finish().unwrap();

    let mut array_gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    array_gz
        .write_all(&std::fs::read(fixture()).unwrap())
        .unwrap();
    let array_gz = array_gz.finish().unwrap();

    for (name, bytes) in [
        ("cards.jsonl", jsonl.into_bytes()),
        ("cards.jsonl.gz", gz),
        ("cards.json.gz", array_gz),
    ] {
        let p = temp_path(name);
        std::fs::write(&p, bytes).unwrap();
        let mut conn = db::open_in_memory().unwrap();
        let stats = import_file(&mut conn, &p);
        std::fs::remove_file(&p).unwrap();
        assert_eq!(stats.unwrap(), FIXTURE_STATS, "{name}");
        assert_eq!(dump(&conn), expected, "{name}");
    }
}

#[test]
fn mana_cost_colors() {
    use super::import::colors_from_mana_cost as f;
    assert_eq!(f("{2}{W/U}{G/P}"), W | U | G);
    assert_eq!(f("{B}{B}{X}{C}"), B);
    assert_eq!(f("{2/R}{S}"), R);
    assert_eq!(f(""), 0);
}

#[test]
fn legality_masks() {
    let conn = imported();
    let c = card(&conn, 5);
    // "standard" and "spellslinger" are not_legal; "arena_cube" is unknown.
    assert_eq!(c.legal, 0);
    assert_eq!(c.banned, formats(&["legacy", "commander"]));
    assert_eq!(c.restricted, formats(&["vintage"]));

    let status =
        |key: &str| format::status(format::bit(key).unwrap(), c.legal, c.banned, c.restricted);
    assert_eq!(status("vintage"), format::Status::Restricted);
    assert_eq!(status("legacy"), format::Status::Banned);
    assert_eq!(status("standard"), format::Status::NotLegal);
    assert_eq!(status("modern"), format::Status::NotLegal, "absent key");

    let c = card(&conn, 9);
    assert_eq!(c.legal, formats(&["legacy", "vintage", "commander"]));
    assert_eq!((c.banned, c.restricted), (0, 0));
}

#[test]
fn battle_defense() {
    let conn = imported();
    let c = card(&conn, 8);
    assert_eq!(c.layout, "transform");
    assert_eq!(c.type_line, s("Battle — Siege // Creature — Elemental"));
    // No top-level defense, power or toughness: the front face's.
    assert_eq!(c.defense, s("3"));
    assert_eq!((c.power, c.toughness), (None, None));
    assert_eq!(c.mana_cost, s("{3}{G}"));
    assert_eq!(c.colors, G);
    assert_eq!(c.name_folded, "invasionofzendikarawakenedskyclave");
    assert_eq!(
        image_normal(&conn, 8),
        s("https://img.example/normal/front/zendikar.jpg")
    );

    let f = faces(&conn, 8);
    assert_eq!(f.len(), 2);
    assert_eq!(
        (f[0].name_folded.as_str(), f[0].defense.as_deref()),
        ("invasionofzendikar", Some("3"))
    );
    assert_eq!(
        (f[1].defense.as_deref(), f[1].power.as_deref()),
        (None, Some("4"))
    );
    assert_eq!(
        f[1].image_normal,
        s("https://img.example/normal/back/zendikar.jpg")
    );

    // Searchable by defense.
    let n: i64 = conn
        .query_row(
            "SELECT count(*) FROM cards WHERE defense IS NOT NULL",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(n, 1);
}

#[test]
fn accented_name_is_folded() {
    let conn = imported();
    let c = card(&conn, 9);
    assert_eq!(c.name, "Lim-Dûl's Vault");
    assert_eq!(c.name_folded, "limdulsvault");
    let id: String = conn
        .query_row(
            "SELECT id FROM cards WHERE name_folded = ?1",
            [crate::model::text::fold("LIM-DUL'S VAULT")],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(id, card_id(9));
    // Partial image_uris: the row keeps what is there.
    assert_eq!(
        images(&conn, 9),
        Some((
            s("https://img.example/small/vault.jpg"),
            s("https://img.example/normal/vault.jpg"),
            None,
            None,
        ))
    );
}

#[test]
fn all_null_images_and_no_unknown_formats() {
    let mut conn = db::open_in_memory().unwrap();
    let p = temp_path("null-images.jsonl");
    std::fs::write(
        &p,
        concat!(
            r#"{"id":"a","name":"Æther Vial","lang":"en","layout":"normal","set":"dst","set_name":"Darksteel","collector_number":"91","rarity":"uncommon","released_at":"2004-02-06","#,
            r#""image_uris":{"small":null,"normal":null,"large":null,"art_crop":null,"png":"https://img.example/png/vial.png"},"#,
            r#""legalities":{"modern":"legal","legacy":"legal","vintage":"legal","pauper":"not_legal"}}"#,
            "\n"
        ),
    )
    .unwrap();
    let stats = import_file(&mut conn, &p);
    std::fs::remove_file(&p).unwrap();
    assert_eq!(
        stats.unwrap(),
        ImportStats {
            cards: 1,
            faces: 0,
            images: 0,
            unknown_formats: 0
        }
    );
    let n: i64 = conn
        .query_row("SELECT count(*) FROM card_images", [], |r| r.get(0))
        .unwrap();
    assert_eq!(n, 0, "all four URLs null: no row");
    let folded: String = conn
        .query_row("SELECT name_folded FROM cards WHERE id = 'a'", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(folded, "aethervial");
    assert_eq!(meta(&conn, "catalog.unknown_formats"), s(""));
}

// ---------------------------------------------------------------------------
// Schema V3 fields, derived data and sets.

/// Import `cards` (JSON objects) as a JSON Lines file into a fresh database.
fn import_json(cards: &[serde_json::Value]) -> Connection {
    let mut conn = db::open_in_memory().unwrap();
    reimport_json(&mut conn, cards);
    conn
}

fn reimport_json(conn: &mut Connection, cards: &[serde_json::Value]) {
    let p = temp_path(&format!("v3-{}.jsonl", rand_suffix()));
    let body: String = cards.iter().map(|c| format!("{c}\n")).collect();
    std::fs::write(&p, body).unwrap();
    let stats = import_file(conn, &p);
    std::fs::remove_file(&p).unwrap();
    assert_eq!(stats.unwrap().cards, cards.len());
}

/// Distinguishes temp files of tests running in parallel.
fn rand_suffix() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    N.fetch_add(1, Ordering::Relaxed)
}

/// A minimal valid card; `extra` fields are merged over it.
fn mk(id: &str, extra: serde_json::Value) -> serde_json::Value {
    let mut c = serde_json::json!({
        "id": id, "oracle_id": format!("o-{id}"), "name": format!("Card {id}"),
        "lang": "en", "layout": "normal", "set": "SET", "set_name": "Set",
        "collector_number": "1", "rarity": "common", "released_at": "2020-01-01",
    });
    for (k, v) in extra.as_object().unwrap() {
        c[k] = v.clone();
    }
    c
}

/// One column of one card.
fn col<T: rusqlite::types::FromSql>(conn: &Connection, id: &str, column: &str) -> T {
    conn.query_row(
        &format!("SELECT {column} FROM cards WHERE id = ?1"),
        [id],
        |r| r.get(0),
    )
    .unwrap()
}

fn face_col<T: rusqlite::types::FromSql>(
    conn: &Connection,
    id: &str,
    face: usize,
    column: &str,
) -> T {
    conn.query_row(
        &format!("SELECT {column} FROM card_faces WHERE card_id = ?1 AND face_index = ?2"),
        rusqlite::params![id, face],
        |r| r.get(0),
    )
    .unwrap()
}

#[test]
fn v3_card_fields() {
    use crate::model::color::C;
    let conn = import_json(&[mk(
        "a",
        serde_json::json!({
            "oracle_text": "Flying (This creature can't be blocked except by creatures with flying or reach.)\n{T}: Add {C} or {G}.",
            "flavor_text": "Roar.",
            "watermark": "phyrexian",
            "frame": "2015",
            "frame_effects": ["legendary", "showcase"],
            "border_color": "borderless",
            "security_stamp": "oval",
            "finishes": ["nonfoil", "foil"],
            "games": ["paper", "mtgo"],
            "promo_types": ["prerelease", "datestamped"],
            "produced_mana": ["G", "C", "T"],
            "color_indicator": ["G"],
            "set_type": "expansion",
            "full_art": true, "textless": true, "oversized": true, "highres_image": true,
            "promo": true, "reprint": true, "reserved": true, "game_changer": true,
            "booster": true, "story_spotlight": true, "variation": true, "content_warning": true,
            "illustration_id": "ill-a",
            "artist": "A & B",
            "artist_ids": ["x", "y", "x"],
            "penny_rank": 123,
            "preview": {"source": "Some Site", "source_uri": "https://example.com", "previewed_at": "2020-01-02"},
            "image_updated_at": "2026-07-13T02:46:16Z",
            "all_parts": [
                {"object": "related_card", "id": "tok", "component": "token", "name": "Saproling"},
                {"object": "related_card", "id": "a", "component": "combo_piece", "name": "Card a"}
            ],
        }),
    )]);
    let text = |c: &str| col::<Option<String>>(&conn, "a", c);
    let int = |c: &str| col::<i64>(&conn, "a", c);
    assert_eq!(text("oracle_text_plain"), s("Flying\n{T}: Add {C} or {G}."));
    assert_eq!(text("flavor_text"), s("Roar."));
    assert_eq!(text("watermark"), s("phyrexian"));
    assert_eq!(text("frame"), s("2015"));
    assert_eq!(text("frame_effects"), s(r#"["legendary","showcase"]"#));
    assert_eq!(text("border_color"), s("borderless"));
    assert_eq!(text("security_stamp"), s("oval"));
    assert_eq!(text("finishes"), s(r#"["nonfoil","foil"]"#));
    assert_eq!(text("games"), s(r#"["paper","mtgo"]"#));
    assert_eq!(text("promo_types"), s(r#"["prerelease","datestamped"]"#));
    // Unknown symbols ("T") are ignored.
    assert_eq!(int("produced_mana"), i64::from(G | C));
    assert_eq!(int("color_indicator"), i64::from(G));
    assert_eq!(text("set_type"), s("expansion"));
    for flag in [
        "full_art",
        "textless",
        "oversized",
        "highres_image",
        "promo",
        "reprint",
        "reserved",
        "game_changer",
        "booster",
        "story_spotlight",
        "variation",
        "content_warning",
    ] {
        assert_eq!(int(flag), 1, "{flag}");
    }
    assert_eq!(text("illustration_id"), s("ill-a"));
    assert_eq!(int("artist_count"), 2, "distinct artist ids");
    assert_eq!(int("penny_rank"), 123);
    assert_eq!(text("preview_source"), s("Some Site"));
    assert_eq!(text("previewed_at"), s("2020-01-02"));
    assert_eq!(text("image_updated_at"), s("2026-07-13T02:46:16Z"));
    // In all_parts, but not as a meld piece.
    assert_eq!(text("meld_role"), None);
    assert_eq!(int("is_default"), 1);
}

#[test]
fn v3_defaults_for_missing_fields() {
    let conn = import_json(&[
        mk("bare", serde_json::json!({})),
        mk(
            "solo",
            serde_json::json!({"artist": "Solo Artist", "oracle_text": "Draw a card."}),
        ),
    ]);
    let text = |id: &str, c: &str| col::<Option<String>>(&conn, id, c);
    let int = |id: &str, c: &str| col::<Option<i64>>(&conn, id, c);
    for c in [
        "oracle_text_plain",
        "flavor_text",
        "watermark",
        "security_stamp",
        "illustration_id",
        "preview_source",
        "previewed_at",
        "image_updated_at",
        "meld_role",
    ] {
        assert_eq!(text("bare", c), None, "{c}");
    }
    for c in ["frame", "border_color", "set_type"] {
        assert_eq!(text("bare", c), s(""), "{c}");
    }
    for c in ["frame_effects", "finishes", "games", "promo_types"] {
        assert_eq!(text("bare", c), s("[]"), "{c}");
    }
    assert_eq!(int("bare", "produced_mana"), Some(0));
    assert_eq!(int("bare", "color_indicator"), None);
    assert_eq!(int("bare", "penny_rank"), None);
    assert_eq!(int("bare", "full_art"), Some(0));
    assert_eq!(int("bare", "artist_count"), Some(0), "no artist");
    // No artist_ids: one artist if the name is there.
    assert_eq!(int("solo", "artist_count"), Some(1));
    assert_eq!(text("solo", "oracle_text_plain"), s("Draw a card."));
}

#[test]
fn v3_multi_faced_fields() {
    use crate::model::color::C;
    let face = |name: &str, extra: serde_json::Value| {
        let mut f = serde_json::json!({"object": "card_face", "name": name, "mana_cost": ""});
        for (k, v) in extra.as_object().unwrap() {
            f[k] = v.clone();
        }
        f
    };
    let conn = import_json(&[mk(
        "dfc",
        serde_json::json!({
            "layout": "transform",
            "artist": "Front Artist",
            "artist_ids": ["f", "b"],
            "produced_mana": ["C"],
            "card_faces": [
                face("Front", serde_json::json!({
                    "oracle_text": "Transform (Turn it over.)",
                    "flavor_text": "Front flavor.",
                    "artist": "Front Artist",
                    "illustration_id": "ill-front",
                })),
                face("Back", serde_json::json!({
                    "oracle_text": "(Reminder only.)",
                    "flavor_text": "Back flavor.",
                    "artist": "Back Artist",
                    "watermark": "selesnya",
                    "color_indicator": ["G", "W"],
                    "illustration_id": "ill-back",
                })),
            ],
        }),
    )]);
    let text = |c: &str| col::<Option<String>>(&conn, "dfc", c);
    // Full text joined like V1; the plain text skips the empty back face.
    assert_eq!(
        text("oracle_text"),
        s("Transform (Turn it over.)\n//\n(Reminder only.)")
    );
    assert_eq!(text("oracle_text_plain"), s("Transform"));
    assert_eq!(text("flavor_text"), s("Front flavor.\n//\nBack flavor."));
    assert_eq!(
        text("watermark"),
        s("selesnya"),
        "from the face that has one"
    );
    assert_eq!(text("illustration_id"), s("ill-front"), "front face's");
    assert_eq!(col::<i64>(&conn, "dfc", "produced_mana"), i64::from(C));
    assert_eq!(
        col::<i64>(&conn, "dfc", "color_indicator"),
        i64::from(G | W)
    );
    assert_eq!(col::<i64>(&conn, "dfc", "artist_count"), 2);

    let ftext = |i: usize, c: &str| face_col::<Option<String>>(&conn, "dfc", i, c);
    assert_eq!(ftext(0, "oracle_text_plain"), s("Transform"));
    assert_eq!(ftext(1, "oracle_text_plain"), s(""));
    assert_eq!(ftext(0, "flavor_text"), s("Front flavor."));
    assert_eq!(
        (ftext(0, "artist"), ftext(1, "artist")),
        (s("Front Artist"), s("Back Artist"))
    );
    assert_eq!(
        (ftext(0, "watermark"), ftext(1, "watermark")),
        (None, s("selesnya"))
    );
    assert_eq!(
        face_col::<Option<i64>>(&conn, "dfc", 0, "color_indicator"),
        None
    );
    assert_eq!(
        face_col::<Option<i64>>(&conn, "dfc", 1, "color_indicator"),
        Some(i64::from(G | W))
    );
}

#[test]
fn v3_fixture_cards() {
    let conn = imported();
    let id = card_id(1);
    // Fixture's all_parts entry has no component: ignored.
    assert_eq!(col::<Option<String>>(&conn, &id, "meld_role"), None);
    assert_eq!(col::<String>(&conn, &id, "games"), r#"["paper"]"#);
    assert_eq!(
        col::<Option<String>>(&conn, &id, "oracle_text_plain"),
        s("Lightning Bolt deals 3 damage to any target.")
    );
    // Every fixture row is in the default universe (one is Japanese-only).
    let n: i64 = conn
        .query_row("SELECT count(*) FROM cards WHERE is_default = 1", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(n, 9);
}

#[test]
fn meld_roles() {
    let parts = serde_json::json!([
        {"object": "related_card", "id": "bruna", "component": "meld_part", "name": "Bruna"},
        {"object": "related_card", "id": "gisela", "component": "meld_part", "name": "Gisela"},
        {"object": "related_card", "id": "brisela", "component": "meld_result", "name": "Brisela"},
        {"object": "related_card", "id": "tok", "component": "token", "name": "Spirit"},
    ]);
    let conn = import_json(&[
        mk("bruna", serde_json::json!({ "all_parts": parts })),
        mk("gisela", serde_json::json!({ "all_parts": parts })),
        mk("brisela", serde_json::json!({ "all_parts": parts })),
        mk("other", serde_json::json!({ "all_parts": parts })),
        mk("null", serde_json::json!({ "all_parts": null })),
    ]);
    let role = |id: &str| col::<Option<String>>(&conn, id, "meld_role");
    assert_eq!(role("bruna"), s("meld_part"));
    assert_eq!(role("gisela"), s("meld_part"));
    assert_eq!(role("brisela"), s("meld_result"));
    assert_eq!(
        role("other"),
        None,
        "only the entry for the card itself counts"
    );
    assert_eq!(role("null"), None);
}

#[test]
fn tokens_and_markers_are_kept() {
    let part = |id: &str, component: &str, name: &str, line: &str| {
        serde_json::json!({"object": "related_card", "id": id, "component": component,
                           "name": name, "type_line": line})
    };
    let parts = serde_json::json!([
        part("maker", "combo_piece", "Maker", "Creature — Elf"),
        part("tok", "token", "Goblin", "Token Creature — Goblin"),
        part("monarch", "combo_piece", "The Monarch", "Card"),
        part(
            "emblem",
            "combo_piece",
            "Chandra Emblem",
            "Emblem — Chandra"
        ),
        part("list", "combo_piece", "Innistrad Checklist", "Card"),
    ]);
    let mut conn = import_json(&[
        mk(
            "maker",
            serde_json::json!({ "all_parts": parts, "type_line": "Creature — Elf" }),
        ),
        mk(
            "tok",
            serde_json::json!({ "all_parts": parts, "type_line": "Token Creature — Goblin" }),
        ),
        mk("other", serde_json::json!({})),
    ]);
    let tokens = |conn: &Connection| -> Vec<(String, String)> {
        conn.prepare("SELECT card_id, token_id FROM card_tokens ORDER BY card_id, token_id")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    };
    let of_maker = |id: &str| ("maker".to_string(), id.to_string());
    assert_eq!(
        tokens(&conn),
        [of_maker("emblem"), of_maker("monarch"), of_maker("tok")]
    );
    reimport_json(&mut conn, &[mk("other", serde_json::json!({}))]);
    assert!(tokens(&conn).is_empty(), "replaced with the cards");
}

/// A printing of Oracle card `oracle` for the derived-data tests.
#[allow(clippy::too_many_arguments)]
fn print(
    id: &str,
    oracle: &str,
    lang: &str,
    set: &str,
    cn: &str,
    released: &str,
    rarity: &str,
    extra: serde_json::Value,
) -> serde_json::Value {
    let mut c = mk(
        id,
        serde_json::json!({
            "oracle_id": oracle, "name": oracle, "lang": lang, "set": set,
            "collector_number": cn, "released_at": released, "rarity": rarity,
        }),
    );
    for (k, v) in extra.as_object().unwrap() {
        c[k] = v.clone();
    }
    c
}

/// A small multi-language catalog, as an `all_cards` file would have it.
fn derived_catalog() -> Vec<serde_json::Value> {
    use serde_json::json;
    vec![
        // Bolt: first printed in "aaa" (two collector numbers, same day).
        print(
            "b1",
            "bolt",
            "en",
            "aaa",
            "10",
            "1993-08-05",
            "common",
            json!({"illustration_id": "i1", "artist": "Rush", "frame": "1993", "games": ["paper"]}),
        ),
        print(
            "b2",
            "bolt",
            "en",
            "aaa",
            "9",
            "1993-08-05",
            "common",
            json!({"illustration_id": "i1", "artist": "Rush", "frame": "1993", "games": ["paper"]}),
        ),
        // Its translation shares the English set + collector number.
        print(
            "b1-de",
            "bolt",
            "de",
            "aaa",
            "9",
            "1993-08-05",
            "common",
            json!({"illustration_id": "i1", "artist": "Rush", "frame": "1993", "games": ["paper"]}),
        ),
        // A reprint with new art, artist, flavor, frame and rarity.
        print(
            "b3",
            "bolt",
            "en",
            "bbb",
            "1",
            "2009-07-17",
            "uncommon",
            json!({"illustration_id": "i2", "artist": "Moeller", "flavor_text": "Zap.",
                     "frame": "2003", "games": ["paper", "mtgo"]}),
        ),
        print(
            "b3-ja",
            "bolt",
            "ja",
            "bbb",
            "1",
            "2009-07-17",
            "uncommon",
            json!({"illustration_id": "i2", "artist": "Moeller", "flavor_text": "ザップ",
                     "frame": "2003", "games": ["paper", "mtgo"]}),
        ),
        // Digital-only reprint, no illustration id, same flavor.
        print(
            "b4",
            "bolt",
            "en",
            "ccc",
            "1",
            "2010-01-01",
            "common",
            json!({"artist": "Moeller", "flavor_text": "Zap.", "frame": "2003", "games": ["mtgo"]}),
        ),
        // Japanese-only printing: default, and Bolt's first Japanese row
        // is b3-ja (earlier), so this is not new_language.
        print(
            "b5-ja",
            "bolt",
            "ja",
            "jpn",
            "1",
            "2021-04-23",
            "rare",
            json!({"illustration_id": "i3", "artist": "Ezoi", "frame": "2015", "games": ["paper"]}),
        ),
    ]
}

#[test]
fn derived_is_default() {
    let conn = import_json(&derived_catalog());
    let default = |id: &str| col::<i64>(&conn, id, "is_default");
    for id in ["b1", "b2", "b3", "b4", "b5-ja"] {
        assert_eq!(default(id), 1, "{id}");
    }
    for id in ["b1-de", "b3-ja"] {
        assert_eq!(default(id), 0, "{id}");
    }
}

#[test]
fn derived_new_flags() {
    let conn = import_json(&derived_catalog());
    let flags = |id: &str| -> [i64; 6] {
        conn.query_row(
            "SELECT new_rarity, new_art, new_artist, new_flavor, new_frame, new_language
             FROM cards WHERE id = ?1",
            [id],
            |r| {
                Ok([
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                ])
            },
        )
        .unwrap()
    };
    //                         rarity art artist flavor frame lang
    // "9" sorts before "10" (numeric collector numbers); no flavor text yet.
    assert_eq!(flags("b2"), [1, 1, 1, 0, 1, 1]);
    assert_eq!(flags("b1"), [0, 0, 0, 0, 0, 0]);
    // Translation: copies its English printing's flags; first German row.
    assert_eq!(flags("b1-de"), [1, 1, 1, 0, 1, 1]);
    assert_eq!(flags("b3"), [1, 1, 1, 1, 1, 0]);
    assert_eq!(flags("b3-ja"), [1, 1, 1, 1, 1, 1]);
    // Same flavor and artist as b3, no illustration id (never "new art").
    assert_eq!(flags("b4"), [0, 0, 0, 0, 0, 0]);
    assert_eq!(flags("b5-ja"), [1, 1, 1, 0, 1, 0]);
}

#[test]
fn derived_oracle_stats() {
    let conn = import_json(&derived_catalog());
    let row: (i64, i64, i64, i64, i64) = conn
        .query_row(
            "SELECT prints, paper_prints, sets, paper_sets, illustrations
             FROM oracle_stats WHERE oracle_id = 'bolt'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .unwrap();
    // Default printings b1 b2 b3 b4 b5-ja; b4 is digital only and has no
    // illustration id.
    assert_eq!(row, (5, 4, 4, 3, 3));
    let n: i64 = conn
        .query_row("SELECT count(*) FROM oracle_stats", [], |r| r.get(0))
        .unwrap();
    assert_eq!(n, 1);
}

#[test]
fn derived_data_is_rebuilt_on_reimport() {
    let mut conn = import_json(&derived_catalog());
    reimport_json(
        &mut conn,
        &[print(
            "x",
            "other",
            "en",
            "zzz",
            "1",
            "2000-01-01",
            "rare",
            serde_json::json!({}),
        )],
    );
    let ids: Vec<String> = conn
        .prepare("SELECT oracle_id FROM oracle_stats")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(ids, ["other"]);
    assert_eq!(col::<i64>(&conn, "x", "new_rarity"), 1);
}

const SETS_JSON: &str = r#"{
  "object": "list", "has_more": false,
  "data": [
    {"object": "set", "id": "1", "code": "MH3", "name": "Modern Horizons 3",
     "set_type": "draft_innovation", "released_at": "2024-06-14", "card_count": 303,
     "digital": false, "block_code": null, "parent_set_code": null,
     "icon_svg_uri": "https://svgs.example/mh3.svg"},
    {"object": "set", "id": "2", "code": "tmh3", "name": "Modern Horizons 3 Tokens",
     "set_type": "token", "released_at": "2024-06-14", "card_count": 40,
     "digital": false, "parent_set_code": "MH3"},
    {"object": "set", "id": "3", "code": "ktk", "name": "Khans of Tarkir",
     "set_type": "expansion", "released_at": "2014-09-26", "block_code": "KTK",
     "block": "Khans of Tarkir", "card_count": 269, "digital": false},
    {"object": "set", "id": "4", "code": "ha1", "name": "Historic Anthology 1",
     "set_type": "box", "card_count": 20, "digital": true}
  ]
}"#;

#[test]
fn sets_import() {
    let mut conn = imported();
    let p = temp_path("sets-20261207.json");
    std::fs::write(&p, SETS_JSON).unwrap();
    let n = import_sets(&mut conn, &p).unwrap();
    assert_eq!(n, 4);

    type SetRow = (
        String,
        String,
        Option<String>,
        Option<String>,
        Option<String>,
        bool,
        i64,
    );
    let set = |code: &str| -> SetRow {
        conn.query_row(
            "SELECT name, set_type, released_at, block_code, parent_set_code, digital, card_count
             FROM sets WHERE code = ?1",
            [code],
            |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                    r.get(6)?,
                ))
            },
        )
        .unwrap()
    };
    assert_eq!(
        set("mh3"),
        (
            "Modern Horizons 3".into(),
            "draft_innovation".into(),
            s("2024-06-14"),
            None,
            None,
            false,
            303
        )
    );
    let icon = |code: &str| -> Option<String> {
        conn.query_row(
            "SELECT icon_svg_uri FROM sets WHERE code = ?1",
            [code],
            |r| r.get(0),
        )
        .unwrap()
    };
    assert_eq!(icon("mh3"), s("https://svgs.example/mh3.svg"));
    assert_eq!(icon("ktk"), None);
    assert_eq!(set("tmh3").4, s("mh3"), "parent code lowercased");
    assert_eq!(set("ktk").3, s("ktk"), "block code lowercased");
    assert_eq!((set("ha1").2, set("ha1").5), (None, true));
    assert_eq!(
        meta(&conn, "catalog.sets_source_file"),
        s(p.file_name().unwrap().to_str().unwrap())
    );
    assert!(meta(&conn, "catalog.sets_imported_at").is_some());

    // Importing cards keeps the sets, and importing sets keeps the cards.
    import_file(&mut conn, &fixture()).unwrap();
    let count = |conn: &Connection, table: &str| -> i64 {
        conn.query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r.get(0))
            .unwrap()
    };
    assert_eq!(count(&conn, "sets"), 4);
    import_sets(&mut conn, &p).unwrap();
    assert_eq!((count(&conn, "cards"), count(&conn, "sets")), (9, 4));
    std::fs::remove_file(&p).unwrap();
}

#[test]
fn sets_import_rejects_bad_file() {
    let mut conn = db::open_in_memory().unwrap();
    let p = temp_path("sets-bad.json");
    std::fs::write(&p, r#"{"data": [{"code": "x"}]}"#).unwrap();
    let err = import_sets(&mut conn, &p).unwrap_err();
    std::fs::remove_file(&p).unwrap();
    assert!(matches!(err, Error::Json(_)), "{err}");
}

#[test]
fn newest_sets_file_picks_latest_date() {
    let dir = temp_path("sets-dir");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    assert_eq!(newest_sets_file(&dir), None);
    for name in [
        "sets-20261101.json",
        "sets-20261207.json",
        "sets-20260101.json",
        "sets-20270101.json.part",
        "default_cards-20261207T100620.jsonl.gz",
    ] {
        std::fs::write(dir.join(name), "{}").unwrap();
    }
    assert_eq!(newest_sets_file(&dir), Some(dir.join("sets-20261207.json")));
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn all_cards_kind() {
    assert_eq!(BulkKind::AllCards.scryfall_type(), "all_cards");
}
