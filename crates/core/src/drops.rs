//! Secret Lair drops, from [MTGJSON](https://mtgjson.com).
//!
//! Scryfall has all drops in one set, `sld`, dated 2019, and doesn't say which
//! card is from which drop. MTGJSON does (`subsets`), for all but some bonus
//! cards, tokens and the like; those are only found in `sld` itself.
//! [`download`] and [`import`] fill the catalog's `card_drops`, and
//! [`crate::sets::with_drops`] lists the drops along with the sets.

use std::fs;
use std::path::{Path, PathBuf};

use rusqlite::{Connection, params};
use serde::Deserialize;

use crate::cards::{SUMMARY_COLUMNS, summary_row};
use crate::catalog::{self, Error};
use crate::model::CardSummary;
use crate::prices::mtgjson;
use crate::sets::CardSet;

#[derive(Deserialize)]
struct SetFile {
    data: Data,
}

#[derive(Deserialize)]
struct Data {
    cards: Vec<Card>,
    #[serde(default)]
    tokens: Vec<Card>,
}

#[derive(Deserialize)]
struct Card {
    identifiers: Identifiers,
    subsets: Option<Vec<String>>,
}

#[derive(Deserialize)]
struct Identifiers {
    #[serde(rename = "scryfallId")]
    scryfall_id: Option<String>,
}

/// Download MTGJSON's Secret Lair set (~1 MB) into `dest_dir`, at most once a
/// day. Older copies are removed after a successful download.
pub fn download(dest_dir: &Path) -> Result<PathBuf, Error> {
    fs::create_dir_all(dest_dir)?;
    mtgjson::fetch_today("SLD.json.xz", dest_dir, "mtgjson-SLD-", ".json.xz")
}

/// Replace the drops with those in MTGJSON's `SLD.json`, optionally xz- or
/// gzip-compressed, returning how many there are. On error the previous ones
/// are kept. Importing cards leaves the drops alone.
pub fn import(conn: &mut Connection, path: &Path) -> Result<usize, Error> {
    let file: SetFile = serde_json::from_reader(mtgjson::open(path)?)?;
    let tx = conn.transaction()?;
    tx.execute("DELETE FROM card_drops", [])?;
    {
        let mut insert =
            tx.prepare("INSERT OR IGNORE INTO card_drops (card_id, name) VALUES (?1, ?2)")?;
        for card in file.data.cards.iter().chain(&file.data.tokens) {
            let Some(id) = &card.identifiers.scryfall_id else {
                continue;
            };
            for name in card.subsets.iter().flatten() {
                insert.execute(params![id, name])?;
            }
        }
    }
    let drops: usize = tx.query_row("SELECT count(DISTINCT name) FROM card_drops", [], |r| {
        r.get(0)
    })?;
    if drops == 0 {
        return Err(Error::Format("no Secret Lair drops in it".into()));
    }
    catalog::note_import(&tx, "catalog.drops_imported_at")?;
    tx.commit()?;
    Ok(drops)
}

/// Every drop with cards in the catalog, by name. A drop comes out when most of
/// its cards do: a few have a card or two that followed later.
pub(crate) fn list(conn: &Connection) -> rusqlite::Result<Vec<CardSet>> {
    let mut stmt = conn.prepare_cached(
        "SELECT d.name, c.released_at, count(*), c.set_code, s.icon_svg_uri
         FROM card_drops d
         JOIN cards c ON c.id = d.card_id
         LEFT JOIN sets s ON s.code = c.set_code
         WHERE c.is_default = 1
         GROUP BY d.name, c.released_at
         ORDER BY d.name, c.released_at",
    )?;
    let mut rows = stmt.query([])?;
    let mut drops: Vec<CardSet> = Vec::new();
    // Cards on the date the last drop has so far.
    let mut most = 0;
    while let Some(r) = rows.next()? {
        let (name, day, count): (String, Option<String>, u32) = (r.get(0)?, r.get(1)?, r.get(2)?);
        match drops.last_mut() {
            Some(drop) if drop.name == name => {
                drop.card_count += count;
                if count > most {
                    (most, drop.released_at) = (count, day);
                }
            }
            _ => {
                most = count;
                drops.push(CardSet {
                    code: r.get(3)?,
                    name,
                    set_type: "box".into(),
                    released_at: day,
                    parent_set_code: None,
                    digital: false,
                    card_count: count,
                    icon_svg_uri: r.get(4)?,
                    is_drop: true,
                });
            }
        }
    }
    Ok(drops)
}

/// The cards of the drop `name`, in the order of [`crate::sets::cards`].
pub(crate) fn cards(conn: &Connection, name: &str) -> rusqlite::Result<Vec<CardSummary>> {
    conn.prepare_cached(&format!(
        "SELECT {SUMMARY_COLUMNS}
         FROM card_drops d
         JOIN cards c ON c.id = d.card_id
         LEFT JOIN card_images i ON i.card_id = c.id
         WHERE d.name = ?1 AND c.is_default = 1
         ORDER BY CAST(c.collector_number AS INTEGER), c.collector_number"
    ))?
    .query_map([name], summary_row)?
    .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{date, db, sets};

    /// Imports `json`, as a file named after the test.
    fn import_json(conn: &mut Connection, name: &str, json: &str) -> Result<usize, Error> {
        let file = format!("scrollrack-drops-{}-{name}.json", std::process::id());
        let path = std::env::temp_dir().join(file);
        fs::write(&path, json).unwrap();
        let result = import(conn, &path);
        fs::remove_file(&path).unwrap();
        result
    }

    const SLD: &str = r#"{"meta": {"date": "2026-12-29"}, "data": {
        "cards": [
            {"identifiers": {"scryfallId": "a"}, "subsets": ["Dune: Spice"]},
            {"identifiers": {"scryfallId": "a"}, "subsets": ["Dune: Spice"]},
            {"identifiers": {"scryfallId": "b"}, "subsets": ["Dune: Spice"]},
            {"identifiers": {"scryfallId": "late"}, "subsets": ["Dune: Spice"]},
            {"identifiers": {"scryfallId": "bonus"}},
            {"identifiers": {"scryfallId": "unknown"}, "subsets": ["Not in the catalog"]},
            {"identifiers": {}, "subsets": ["No id"]}
        ],
        "tokens": [{"identifiers": {"scryfallId": "t"}, "subsets": ["Artist Series"]}]
    }}"#;

    fn catalog() -> Connection {
        let conn = db::open_in_memory().unwrap();
        conn.execute_batch(
            "INSERT INTO sets (code, name, set_type, released_at, card_count, icon_svg_uri)
             VALUES ('sld', 'Secret Lair Drop', 'box', '2019-12-02', 5, 'https://x/sld.svg'),
                    ('trk', 'Star Trek', 'expansion', '2026-11-30', 9, NULL)",
        )
        .unwrap();
        for (id, number, day) in [
            ("late", "9", "2026-10-01"),
            ("b", "11", "2026-11-30"),
            ("a", "10", "2026-11-30"),
            ("t", "1", "2020-01-01"),
            ("bonus", "900", "2026-11-30"),
        ] {
            conn.execute(
                "INSERT INTO cards (id, name, name_folded, lang, layout, set_code, set_name,
                                    collector_number, rarity, released_at)
                 VALUES (?1, ?1, ?1, 'en', 'normal', 'sld', 'Secret Lair Drop', ?2, 'rare', ?3)",
                [id, number, day],
            )
            .unwrap();
        }
        conn
    }

    #[test]
    fn drops_are_listed_by_their_own_date() {
        let mut conn = catalog();
        assert_eq!(sets::with_drops(&conn).unwrap(), sets::list(&conn).unwrap());
        assert_eq!(import_json(&mut conn, "list", SLD).unwrap(), 3);

        let all = sets::with_drops(&conn).unwrap();
        let shown: Vec<_> = (all.iter())
            .map(|s| {
                (
                    s.name.as_str(),
                    s.released_at.as_deref().unwrap(),
                    s.card_count,
                )
            })
            .collect();
        assert_eq!(
            shown,
            [
                ("Star Trek", "2026-11-30", 9),
                ("Secret Lair Drop", "2019-12-02", 5),
                ("Artist Series", "2020-01-01", 1),
                // One card is from another day.
                ("Dune: Spice", "2026-11-30", 3),
            ]
        );
        assert_eq!(all[3].icon_svg_uri.as_deref(), Some("https://x/sld.svg"));
        assert_eq!(all[3].type_label(), "Secret Lair drop");
        // Not a set to search for or feature.
        assert_eq!(sets::list(&conn).unwrap().len(), 2);

        // On the timeline, after the sets of the day.
        let today = date::parse_ymd("2026-12-29").unwrap();
        let timeline: Vec<Vec<String>> = sets::timeline(all, today)
            .into_iter()
            .map(|s| s.sets.into_iter().map(|(s, _)| s.name).collect())
            .collect();
        assert_eq!(
            timeline,
            [
                vec!["Star Trek", "Dune: Spice"],
                vec!["Artist Series"],
                vec!["Secret Lair Drop"],
            ]
        );
    }

    #[test]
    fn cards_of_a_drop() {
        let mut conn = catalog();
        import_json(&mut conn, "cards", SLD).unwrap();
        let ids = |set: &CardSet| -> Vec<String> {
            let cards = sets::cards(&conn, set).unwrap();
            cards.into_iter().map(|c| c.id).collect()
        };
        let all = sets::with_drops(&conn).unwrap();
        assert_eq!(ids(&all[3]), ["late", "a", "b"]);
        // The set still has everything.
        assert_eq!(ids(&all[1]), ["t", "late", "a", "b", "bonus"]);
    }

    #[test]
    fn found_as_secret_lair() {
        let mut conn = catalog();
        import_json(&mut conn, "find", SLD).unwrap();
        let drop = &sets::with_drops(&conn).unwrap()[3];
        for q in ["", "spice", "secret lair", "Secret Lair Dune", "sld"] {
            assert!(drop.matches(q), "{q:?}");
        }
        assert!(!drop.matches("trek"));
    }

    #[test]
    fn a_bad_file_keeps_the_drops() {
        let mut conn = catalog();
        import_json(&mut conn, "good", SLD).unwrap();
        let none = r#"{"data": {"cards": [{"identifiers": {"scryfallId": "a"}}]}}"#;
        assert!(matches!(
            import_json(&mut conn, "none", none),
            Err(Error::Format(_))
        ));
        assert!(matches!(
            import_json(&mut conn, "bad", "{}"),
            Err(Error::Json(_))
        ));
        assert_eq!(list(&conn).unwrap().len(), 2);
    }
}
