use std::cell::{Cell, RefCell};

use super::*;

const NOW: i64 = 1_798_600_000;

fn state(cards: Record, prices: Record) -> State {
    State {
        cards,
        prices,
        ..State::default()
    }
}

fn imported(at: i64) -> Record {
    Record {
        imported_at: Some(at),
        ..Record::default()
    }
}

#[test]
fn what_is_due() {
    use Part::{Cards, Prices};
    let hours = |n: i64| Duration::from_secs((n * HOUR) as u64);

    let never = State::default();
    assert_eq!(never.due(NOW), [Cards, Prices]);
    assert_eq!(never.next(NOW), Duration::ZERO);

    let fresh = state(imported(NOW), imported(NOW));
    assert_eq!(fresh.due(NOW), []);
    assert_eq!(fresh.next(NOW), hours(24));
    assert_eq!(fresh.due(NOW + DAY - 1), []);
    assert_eq!(fresh.due(NOW + DAY), [Cards]);
    assert_eq!(fresh.due(NOW + 7 * DAY), [Cards, Prices]);
    // The clock was wrong at the time.
    assert_eq!(fresh.due(NOW - 1), [Cards, Prices]);

    // Nothing new there: soon again, but not at once.
    let checked = Record {
        checked_at: Some(NOW),
        ..imported(NOW - 2 * DAY)
    };
    let checked = state(checked, imported(NOW));
    assert_eq!(checked.due(NOW), []);
    assert_eq!(checked.next(NOW), hours(6));

    // Only the user's asking gets the history again, and once a day.
    assert_eq!(fresh.wanted(NOW), [Cards]);
    assert_eq!(fresh.wanted(NOW + DAY), [Cards, Prices]);
}

#[test]
fn failures_are_retried_less_and_less_often() {
    let failed = |failures| {
        let record = Record {
            failed_at: Some(NOW),
            failures,
            ..imported(NOW - 3 * DAY)
        };
        state(record, imported(NOW)).next(NOW).as_secs() / 60
    };
    let waits = [1, 2, 3, 4, 5, 6, u32::MAX].map(failed);
    assert_eq!(waits, [15, 60, 240, 960, 1440, 1440, 1440]);

    // An import from elsewhere since then settles it.
    let record = Record {
        failed_at: Some(NOW - HOUR),
        failures: 9,
        ..imported(NOW)
    };
    assert_eq!(state(record, imported(NOW)).next(NOW).as_secs(), DAY as u64);
}

/// Files made on the spot, that say `day`.
#[derive(Default)]
struct Made {
    day: Cell<u32>,
    /// Can't be reached.
    offline: Cell<bool>,
    /// The next card file breaks off.
    broken: Cell<bool>,
    /// The kind asked for, and the file there was.
    asked: RefCell<Vec<(BulkKind, Option<String>)>>,
}

fn offline() -> catalog::Error {
    std::io::Error::other("no network").into()
}

impl Source for Made {
    fn cards(
        &self,
        kind: BulkKind,
        have: Option<&str>,
        dir: &Path,
        progress: &mut dyn FnMut(Bytes),
    ) -> Result<Option<PathBuf>, catalog::Error> {
        (self.asked.borrow_mut()).push((kind, have.map(str::to_string)));
        if self.offline.get() {
            return Err(offline());
        }
        let name = format!("{}-{}.jsonl.gz", kind.scryfall_type(), self.day.get());
        if have == Some(name.as_str()) {
            return Ok(None);
        }
        let path = dir.join(name);
        progress(Bytes {
            done: 5,
            total: Some(10),
        });
        // As the real one: whatever is there is good.
        if !path.exists() {
            let cards: String = (0..=self.day.get())
                .map(|i| {
                    let card = serde_json::json!({
                        "id": format!("card-{i}"), "name": format!("Card {i}"), "lang": "en",
                        "layout": "normal", "set": "one", "set_name": "One", "rarity": "rare",
                        "collector_number": i.to_string(), "released_at": "2026-01-01",
                    });
                    format!("{card}\n")
                })
                .collect();
            let end = if self.broken.take() { "{\"id\": " } else { "" };
            fs::write(&path, cards + end)?;
        }
        Ok(Some(path))
    }

    fn sets(&self, dir: &Path) -> Result<PathBuf, catalog::Error> {
        let path = dir.join(format!("sets-{}.json", self.day.get()));
        let set = serde_json::json!({"code": "one", "name": "One", "set_type": "expansion"});
        fs::write(&path, serde_json::json!({"data": [set]}).to_string())?;
        Ok(path)
    }

    fn drops(&self, _: &Path) -> Result<PathBuf, catalog::Error> {
        // Never stops the rest.
        Err(offline())
    }

    fn prices(&self, dir: &Path) -> Result<Files, catalog::Error> {
        if self.offline.get() {
            return Err(offline());
        }
        let files = Files {
            prices: dir.join("prices.json"),
            identifiers: dir.join("ids.csv"),
        };
        fs::write(&files.identifiers, "uuid,scryfallId\nu,card-0\n")?;
        let prices = r#"{"meta": {"date": "2026-12-30"}, "data": {"u": {"paper": {"tcgplayer":
            {"retail": {"normal": {"2026-12-30": 1.5}}}}}}}"#;
        fs::write(&files.prices, prices)?;
        Ok(files)
    }
}

/// A place for a catalog, removed with this.
struct Place(PathBuf);

impl Place {
    fn new(name: &str) -> Self {
        let dir = format!("scrollrack-refresh-{}-{name}", std::process::id());
        let dir = std::env::temp_dir().join(dir);
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Place(dir)
    }

    fn catalog(&self) -> PathBuf {
        self.0.join("catalog.sqlite")
    }

    fn update(&self, source: &Made, part: Part) -> Result<bool, Error> {
        update(&self.catalog(), source, part, |_| {})
    }

    fn state(&self) -> State {
        State::read(&db::open_read_only(self.catalog()).unwrap()).unwrap()
    }

    fn count(&self, table: &str) -> usize {
        let conn = db::open_read_only(self.catalog()).unwrap();
        let sql = format!("SELECT count(*) FROM {table}");
        conn.query_row(&sql, [], |r| r.get(0)).unwrap()
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn updates_what_is_new() {
    let place = Place::new("new");
    let source = Made::default();
    let mut stages = Vec::new();
    let first = update(&place.catalog(), &source, Part::Cards, |s| stages.push(s));
    assert!(first.unwrap());
    let half = Bytes {
        done: 5,
        total: Some(10),
    };
    assert_eq!(
        stages,
        [
            Stage::Downloading(Bytes::default()),
            Stage::Downloading(half),
            Stage::Importing
        ]
    );
    assert_eq!((place.count("cards"), place.count("sets")), (1, 1));
    assert!(place.update(&source, Part::Prices).unwrap());
    assert_eq!(place.count("price_history"), 1);
    assert_eq!(place.state().due(now()), []);
    assert!(place.state().next(now()) > Duration::from_secs(23 * 3600));

    // The same files still.
    assert!(!place.update(&source, Part::Cards).unwrap());
    let have = Some("default_cards-0.jsonl.gz".to_string());
    assert_eq!(
        source.asked.take(),
        [
            (BulkKind::DefaultCards, None),
            (BulkKind::DefaultCards, have)
        ]
    );

    let before = place.state().imported();
    source.day.set(2);
    assert!(place.update(&source, Part::Cards).unwrap());
    assert_eq!(place.count("cards"), 3);
    assert_eq!(place.count("price_history"), 1, "left alone");
    assert!(place.state().imported().parts >= before.parts);
}

#[test]
fn a_look_without_news_is_not_an_import() {
    let place = Place::new("look");
    let source = Made::default();
    place.update(&source, Part::Cards).unwrap();
    let conn = db::open(place.catalog()).unwrap();
    let old = now() - 3 * DAY;
    conn.execute(
        "UPDATE meta SET value = ?1 WHERE key = 'catalog.imported_at'",
        [old.to_string()],
    )
    .unwrap();
    assert_eq!(place.state().due(now()), Part::ALL);
    assert!(!place.update(&source, Part::Cards).unwrap());
    assert_eq!(place.state().imported().parts[0], Some(old));
    assert_eq!(place.state().due(now()), [Part::Prices]);
}

#[test]
fn a_failure_keeps_what_there_was() {
    let place = Place::new("failure");
    let source = Made::default();
    place.update(&source, Part::Cards).unwrap();
    place.update(&source, Part::Prices).unwrap();

    source.day.set(1);
    source.offline.set(true);
    for failures in 1..=2 {
        assert!(place.update(&source, Part::Cards).is_err());
        assert_eq!(place.state().cards.failures, failures);
    }
    assert_eq!(place.state().due(now()), [], "not at once");
    source.offline.set(false);

    // Broken: the next time it's downloaded again.
    source.broken.set(true);
    let error = place.update(&source, Part::Cards).unwrap_err();
    assert!(matches!(
        error,
        Error::Catalog(catalog::Error::JsonLine { .. })
    ));
    assert_eq!(place.count("cards"), 1);
    assert!(place.update(&source, Part::Cards).unwrap());
    assert_eq!(place.count("cards"), 2);
    assert_eq!(place.state().cards.failures, 0);
}

#[test]
fn a_catalog_keeps_its_kind_of_cards() {
    let place = Place::new("kind");
    db::open(place.catalog())
        .unwrap()
        .execute(
            "INSERT INTO meta VALUES ('catalog.source_file', 'all_cards-1.jsonl.gz')",
            [],
        )
        .unwrap();
    let source = Made::default();
    place.update(&source, Part::Cards).unwrap();
    assert_eq!(source.asked.borrow()[0].0, BulkKind::AllCards);
}

#[test]
fn a_file_of_any_name_keeps_its_languages() {
    let place = Place::new("languages");
    let source = Made::default();
    let file = place.0.join("bulk.json");
    let import = |langs: &[&str]| {
        let cards = langs.iter().map(|lang| {
            serde_json::json!({
                "id": format!("card-{lang}"), "name": "Card", "lang": lang,
                "layout": "normal", "set": "one", "set_name": "One", "rarity": "rare",
                "collector_number": "1", "released_at": "2026-01-01",
            })
        });
        fs::write(&file, serde_json::Value::from_iter(cards).to_string()).unwrap();
        catalog::import_file(&mut db::open(place.catalog()).unwrap(), &file).unwrap();
        place.update(&source, Part::Cards).unwrap();
        source.asked.take()[0].0
    };
    assert_eq!(import(&["en", "ja"]), BulkKind::AllCards);
    assert_eq!(import(&["en"]), BulkKind::DefaultCards);
}

#[test]
fn a_set_list_alone_is_a_change_but_not_an_update() {
    let place = Place::new("sets");
    let source = Made::default();
    place.update(&source, Part::Cards).unwrap();
    let conn = db::open(place.catalog()).unwrap();
    let change = |key: &str| {
        let before = place.state();
        conn.execute("INSERT OR REPLACE INTO meta VALUES (?1, '1')", [key])
            .unwrap();
        let after = place.state();
        assert_ne!(after.imported(), before.imported());
        assert_eq!(after.cards, before.cards);
    };
    assert!(place.state().sets[0].is_some());
    change("catalog.sets_imported_at");
    change("catalog.drops_imported_at");
}

#[test]
fn an_outdated_catalog_is_imported_again() {
    let place = Place::new("outdated");
    let source = Made::default();
    db::create_outdated(&place.catalog())
        .unwrap()
        .execute(
            "INSERT INTO meta VALUES ('catalog.source_file', 'default_cards-0.jsonl.gz')",
            [],
        )
        .unwrap();
    source.offline.set(true);
    assert!(place.update(&source, Part::Cards).is_err());
    source.offline.set(false);
    source.asked.take();
    // It's up to date by now, but not what's in it.
    assert!(place.update(&source, Part::Cards).unwrap());
    let have = Some("default_cards-outdated".to_string());
    assert_eq!(source.asked.take(), [(BulkKind::DefaultCards, have)]);
    assert!(!place.update(&source, Part::Cards).unwrap());
}

#[test]
fn a_catalog_upgraded_elsewhere_is_imported_again() {
    let place = Place::new("upgraded");
    let source = Made::default();
    db::create_outdated(&place.catalog())
        .unwrap()
        .execute(
            "INSERT INTO meta VALUES ('catalog.source_file', 'default_cards-0.jsonl.gz')",
            [],
        )
        .unwrap();
    // As `scrollrack search` does.
    drop(db::open(place.catalog()).unwrap());
    assert!(place.update(&source, Part::Cards).unwrap());
    assert!(!place.update(&source, Part::Cards).unwrap());
}

#[test]
fn one_at_a_time_and_none_for_a_newer_catalog() {
    let place = Place::new("lock");
    let source = Made::default();
    let held = lock(&place.catalog()).unwrap();
    let busy = place.update(&source, Part::Cards);
    assert!(matches!(busy, Err(Error::Busy)));
    assert!(!place.catalog().exists());
    drop(held);
    assert!(place.update(&source, Part::Cards).unwrap());

    let conn = db::open(place.catalog()).unwrap();
    conn.pragma_update(None, "user_version", db::SCHEMA_VERSION + 1)
        .unwrap();
    source.day.set(1);
    let newer = place.update(&source, Part::Cards);
    assert!(matches!(newer, Err(Error::Newer)));
}

#[test]
fn readers_have_the_old_cards_until_the_new_ones_are_complete() {
    let place = Place::new("readers");
    let source = Made::default();
    place.update(&source, Part::Cards).unwrap();
    let reader = db::open_read_only(place.catalog()).unwrap();
    let count = || -> u32 {
        reader
            .query_row("SELECT count(*) FROM cards", [], |r| r.get(0))
            .unwrap()
    };
    let user = db::open_user(place.0.join("user.sqlite"), place.catalog()).unwrap();

    let mut writer = db::open(place.catalog()).unwrap();
    let tx = writer.transaction().unwrap();
    tx.execute("DELETE FROM cards", []).unwrap();
    assert_eq!(count(), 1);
    // Nor do they hold up the user's own changes.
    crate::decks::create_deck(&user, "Meanwhile", None).unwrap();
    tx.commit().unwrap();
    assert_eq!(count(), 0);
}
