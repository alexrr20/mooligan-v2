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
    std::env::temp_dir().join(format!("mooligan-catalog-{}-{name}", std::process::id()))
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
    tix: Option<f64>,
    edhrec_rank: Option<i64>,
}

fn card(conn: &Connection, id_suffix: u8) -> CardRow {
    conn.query_row(
        "SELECT oracle_id, name, name_folded, lang, layout, mana_cost, cmc, type_line,
                oracle_text, power, toughness, defense, colors, color_identity, keywords,
                legal_formats, banned_formats, restricted_formats, set_code,
                digital, usd, usd_foil, eur, tix, edhrec_rank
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
    assert_eq!(c.name_folded, "lightning bolt");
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
                name_folded: "delver of secrets".into(),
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
                name_folded: "insectile aberration".into(),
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
    assert_eq!(c.name_folded, "fire // ice");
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
    assert_eq!(c.name_folded, "invasion of zendikar // awakened skyclave");
    assert_eq!(
        image_normal(&conn, 8),
        s("https://img.example/normal/front/zendikar.jpg")
    );

    let f = faces(&conn, 8);
    assert_eq!(f.len(), 2);
    assert_eq!(
        (f[0].name_folded.as_str(), f[0].defense.as_deref()),
        ("invasion of zendikar", Some("3"))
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
    assert_eq!(c.name_folded, "lim-dul's vault");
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
    assert_eq!(folded, "aether vial");
    assert_eq!(meta(&conn, "catalog.unknown_formats"), s(""));
}
