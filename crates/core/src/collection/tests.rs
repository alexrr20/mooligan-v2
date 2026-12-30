use rusqlite::{Connection, params};

use super::*;
use crate::decks::tests::catalog;
use crate::model::Marketplace::{Cardmarket, TcgPlayer};

fn slot(card: &str, finish: Finish, condition: Condition, lang: Option<&str>) -> Slot {
    Slot {
        card_id: card.into(),
        finish,
        condition,
        lang: lang.map(Into::into),
    }
}

fn foil(card: &str) -> Slot {
    slot(card, Finish::Foil, Condition::NearMint, None)
}

fn all(conn: &Connection) -> Vec<CollectionEntry> {
    list(
        conn,
        &ListOptions {
            limit: 1000,
            ..Default::default()
        },
    )
    .unwrap()
    .entries
}

/// `(card_id, finish, condition, lang, quantity)` of the live entries, by name.
fn summary(conn: &Connection) -> Vec<(String, Finish, Condition, String, u32)> {
    all(conn)
        .into_iter()
        .map(|e| (e.card_id, e.finish, e.condition, e.lang, e.quantity))
        .collect()
}

fn entry(
    card: &str,
    finish: Finish,
    condition: Condition,
    lang: &str,
    n: u32,
) -> (String, Finish, Condition, String, u32) {
    (card.into(), finish, condition, lang.into(), n)
}

/// Every row, deleted ones too: `(card_id, finish, quantity, deleted)`.
fn raw_rows(conn: &Connection) -> Vec<(String, String, String, String, u32, bool)> {
    conn.prepare(
        "SELECT card_id, finish, condition, lang, quantity, deleted_at IS NOT NULL
         FROM collection_cards ORDER BY card_id, finish, condition, lang",
    )
    .unwrap()
    .query_map([], |r| {
        Ok((
            r.get(0)?,
            r.get(1)?,
            r.get(2)?,
            r.get(3)?,
            r.get(4)?,
            r.get(5)?,
        ))
    })
    .unwrap()
    .collect::<Result<_, _>>()
    .unwrap()
}

fn ids(page: &CollectionPage) -> Vec<&str> {
    page.entries.iter().map(|e| e.card_id.as_str()).collect()
}

use Condition::{LightlyPlayed as Lp, NearMint as Nm};
use Finish::{Foil, Nonfoil};

// ---------------------------------------------------------------------------
// Writes

#[test]
fn add_and_remove_copies() {
    let conn = catalog();
    assert_eq!(add(&conn, &Slot::new("bolt-m10"), 2).unwrap(), 2);
    assert_eq!(add(&conn, &Slot::new("bolt-m10"), 1).unwrap(), 3);
    let row_id = all(&conn)[0].id.clone();
    assert_eq!(add(&conn, &Slot::new("bolt-m10"), -5).unwrap(), 0);
    assert!(all(&conn).is_empty());
    assert_eq!(
        raw_rows(&conn),
        [(
            "bolt-m10".into(),
            "nonfoil".into(),
            "nm".into(),
            "en".into(),
            3,
            true
        )]
    );
    assert_eq!(add(&conn, &Slot::new("bolt-m10"), -1).unwrap(), 0);
    // Revived, not re-inserted.
    assert_eq!(add(&conn, &Slot::new("bolt-m10"), 1).unwrap(), 1);
    let e = &all(&conn)[0];
    assert_eq!(e.id, row_id);
    assert_eq!(e.quantity, 1);
    assert_eq!(raw_rows(&conn).len(), 1);
}

#[test]
fn finishes_follow_the_printing() {
    let conn = catalog();
    conn.execute(
        "UPDATE cards SET finishes = '[\"nonfoil\",\"foil\"]' WHERE id = 'bolt-m10'",
        [],
    )
    .unwrap();
    let etched = slot("bolt-m10", Finish::Etched, Condition::NearMint, None);
    assert!(matches!(
        add(&conn, &etched, 1),
        Err(Error::UnavailableFinish {
            finish: "etched",
            ..
        })
    ));
    assert!(set_quantity(&conn, &etched, 2).is_err());
    assert_eq!(add(&conn, &foil("bolt-m10"), 1).unwrap(), 1);
    let id = all(&conn)[0].id.clone();
    assert!(update_entry(&conn, &id, &etched).is_err());
    // Rows that already exist (e.g. imported) can always lose copies.
    conn.execute("UPDATE collection_cards SET finish = 'etched'", [])
        .unwrap();
    assert_eq!(add(&conn, &etched, -1).unwrap(), 0);
    // No finishes known: anything goes.
    assert_eq!(
        add(
            &conn,
            &slot("guide", Finish::Etched, Condition::NearMint, None),
            1
        )
        .unwrap(),
        1
    );
}

#[test]
fn slots_are_distinct_by_finish_condition_and_language() {
    let conn = catalog();
    add(&conn, &Slot::new("bolt-m10"), 1).unwrap();
    add(&conn, &foil("bolt-m10"), 2).unwrap();
    add(&conn, &slot("bolt-m10", Nonfoil, Lp, None), 3).unwrap();
    add(&conn, &slot("bolt-m10", Nonfoil, Nm, Some(" JA ")), 4).unwrap();
    // `None` is the printing's own language.
    add(&conn, &slot("bolt-m10", Nonfoil, Nm, Some("en")), 10).unwrap();
    assert_eq!(
        summary(&conn),
        [
            entry("bolt-m10", Nonfoil, Nm, "en", 11),
            entry("bolt-m10", Nonfoil, Nm, "ja", 4),
            entry("bolt-m10", Nonfoil, Lp, "en", 3),
            entry("bolt-m10", Foil, Nm, "en", 2),
        ],
        "finish, then condition, then language"
    );
}

#[test]
fn writes_validate_and_store_oracle_ids() {
    let conn = catalog();
    assert!(matches!(
        add(&conn, &Slot::new("nope"), 1),
        Err(Error::UnknownCard(id)) if id == "nope"
    ));
    assert!(matches!(
        set_quantity(&conn, &slot("nope", Nonfoil, Nm, Some("en")), 1),
        Err(Error::UnknownCard(_))
    ));
    add(&conn, &Slot::new("nooracle"), 1).unwrap();
    add(&conn, &Slot::new("bolt-2xm"), 1).unwrap();
    let oracle: Vec<(String, String)> = all(&conn)
        .into_iter()
        .map(|e| (e.card_id, e.oracle_id))
        .collect();
    assert!(oracle.contains(&("nooracle".into(), "nooracle".into())));
    assert!(oracle.contains(&("bolt-2xm".into(), "o-bolt".into())));
}

#[test]
fn set_quantity_sets_deletes_and_skips_unchanged() {
    let conn = catalog();
    set_quantity(&conn, &Slot::new("cs"), 4).unwrap();
    let before = all(&conn)[0].updated_at;
    set_quantity(&conn, &Slot::new("cs"), 4).unwrap();
    assert_eq!(all(&conn)[0].updated_at, before, "unchanged: not rewritten");
    set_quantity(&conn, &Slot::new("cs"), 2).unwrap();
    let after = all(&conn)[0].clone();
    assert_eq!(after.quantity, 2);
    assert!(after.updated_at > before);
    set_quantity(&conn, &Slot::new("cs"), 0).unwrap();
    assert!(all(&conn).is_empty());
    set_quantity(&conn, &Slot::new("cs"), 0).unwrap();
    assert_eq!(raw_rows(&conn).len(), 1);
}

#[test]
fn printing_missing_from_catalog() {
    let conn = catalog();
    conn.execute(
        "INSERT INTO collection_cards (id, card_id, oracle_id, finish, condition, lang,
                                       quantity, created_at, updated_at)
         VALUES ('row', 'old', 'o-bolt', 'nonfoil', 'nm', 'en', 2, 1, 1)",
        [],
    )
    .unwrap();
    let e = &all(&conn)[0];
    assert_eq!(e.card, None);
    assert_eq!(e.oracle_id, "o-bolt");
    assert_eq!(e.unit_price(TcgPlayer), None);
    // Changeable with an explicit language, not without.
    assert!(matches!(
        add(&conn, &Slot::new("old"), 1),
        Err(Error::UnknownCard(_))
    ));
    let s = slot("old", Nonfoil, Nm, Some("en"));
    assert_eq!(add(&conn, &s, 1).unwrap(), 3);
    assert_eq!(add(&conn, &s, -3).unwrap(), 0);
    assert!(matches!(add(&conn, &s, 1), Err(Error::UnknownCard(_))));
}

#[test]
fn update_entry_in_place() {
    let conn = catalog();
    add(&conn, &Slot::new("bolt-m10"), 3).unwrap();
    let e = all(&conn)[0].clone();
    update_entry(&conn, &e.id, &slot("bolt-2xm", Foil, Lp, Some("de"))).unwrap();
    let u = all(&conn)[0].clone();
    assert_eq!(u.id, e.id, "same row");
    assert_eq!(
        (
            u.card_id.as_str(),
            u.finish,
            u.condition,
            u.lang.as_str(),
            u.quantity
        ),
        ("bolt-2xm", Foil, Lp, "de", 3)
    );
    assert!(u.updated_at > e.updated_at);
    // Same slot: nothing to do.
    update_entry(&conn, &e.id, &slot("bolt-2xm", Foil, Lp, Some("de"))).unwrap();
    assert_eq!(all(&conn)[0], u);
}

#[test]
fn update_entry_merges() {
    let conn = catalog();
    add(&conn, &Slot::new("bolt-m10"), 3).unwrap();
    add(&conn, &foil("bolt-m10"), 1).unwrap();
    let nonfoil = all(&conn)
        .into_iter()
        .find(|e| e.finish == Nonfoil)
        .unwrap();
    update_entry(&conn, &nonfoil.id, &foil("bolt-m10")).unwrap();
    assert_eq!(summary(&conn), [entry("bolt-m10", Foil, Nm, "en", 4)]);
    assert_eq!(raw_rows(&conn).len(), 2, "the old row is soft-deleted");

    // Into a soft-deleted row: revived with the entry's copies.
    let foil_entry = all(&conn)[0].clone();
    update_entry(&conn, &foil_entry.id, &Slot::new("bolt-m10")).unwrap();
    assert_eq!(summary(&conn), [entry("bolt-m10", Nonfoil, Nm, "en", 4)]);
    assert_eq!(all(&conn)[0].id, nonfoil.id);
    assert_eq!(raw_rows(&conn).len(), 2);
}

#[test]
fn update_entry_validates() {
    let conn = catalog();
    add(&conn, &Slot::new("bolt-m10"), 1).unwrap();
    let e = all(&conn)[0].clone();
    assert!(matches!(
        update_entry(&conn, "nope", &Slot::new("bolt-m10")),
        Err(Error::NotFound(id)) if id == "nope"
    ));
    assert!(matches!(
        update_entry(&conn, &e.id, &Slot::new("nope")),
        Err(Error::UnknownCard(_))
    ));
    add(&conn, &Slot::new("bolt-m10"), -1).unwrap();
    assert!(matches!(
        update_entry(&conn, &e.id, &foil("bolt-m10")),
        Err(Error::NotFound(_))
    ));
}

// ---------------------------------------------------------------------------
// Reads

/// bolt-m10 ×4 ($2), bolt-2xm foil ×1 ($5), guide ×1 ($3), cs ×2 ($1),
/// elf ×1 (no price), mountain ×10 (no price).
fn sample(conn: &Connection) {
    add(conn, &Slot::new("bolt-m10"), 4).unwrap();
    add(conn, &foil("bolt-2xm"), 1).unwrap();
    add(conn, &Slot::new("guide"), 1).unwrap();
    add(conn, &Slot::new("cs"), 2).unwrap();
    add(conn, &Slot::new("elf"), 1).unwrap();
    add(conn, &Slot::new("mountain"), 10).unwrap();
}

#[test]
fn list_sorts() {
    let conn = catalog();
    sample(&conn);
    let page = |sort| {
        list(
            &conn,
            &ListOptions {
                sort,
                ..Default::default()
            },
        )
        .unwrap()
    };
    let by_name = page(Sort::Name);
    assert_eq!(by_name.total, 6);
    assert_eq!(
        ids(&by_name),
        ["cs", "guide", "bolt-2xm", "bolt-m10", "elf", "mountain"],
        "by name, then newest printing"
    );
    assert_eq!(
        ids(&page(Sort::Value)),
        ["bolt-m10", "bolt-2xm", "guide", "cs", "elf", "mountain"],
        "8, 5, 3, 2, then unpriced by name"
    );
    conn.execute("UPDATE cards SET eur_foil = 9 WHERE id = 'bolt-2xm'", [])
        .unwrap();
    let by_eur = ListOptions {
        sort: Sort::Value,
        market: Marketplace::Cardmarket,
        ..Default::default()
    };
    assert_eq!(
        ids(&list(&conn, &by_eur).unwrap()),
        ["bolt-2xm", "bolt-m10", "cs", "guide", "elf", "mountain"],
        "9, 6, then unpriced by name"
    );
    assert_eq!(
        ids(&page(Sort::Set)),
        ["cs", "bolt-2xm", "elf", "guide", "bolt-m10", "mountain"],
        "newest set first, then collector number"
    );
    add(&conn, &Slot::new("elf"), 1).unwrap();
    assert_eq!(ids(&page(Sort::Updated))[0], "elf");
    assert_eq!(ids(&page(Sort::Updated))[1], "mountain");

    let e = &by_name.entries[2];
    assert_eq!(e.card.as_ref().unwrap().name, "Lightning Bolt");
    assert_eq!(e.unit_price(TcgPlayer), Some(5.0), "foil price");
    assert_eq!(by_name.entries[3].unit_price(TcgPlayer), Some(2.0));
    assert_eq!(by_name.entries[3].unit_price(Cardmarket), Some(1.5));
}

#[test]
fn list_pages() {
    let conn = catalog();
    sample(&conn);
    let page = |limit, offset| {
        list(
            &conn,
            &ListOptions {
                limit,
                offset,
                ..Default::default()
            },
        )
        .unwrap()
    };
    let p = page(2, 0);
    assert_eq!((ids(&p), p.total), (vec!["cs", "guide"], 6));
    let p = page(2, 4);
    assert_eq!((ids(&p), p.total), (vec!["elf", "mountain"], 6));
    let p = page(2, 6);
    assert_eq!((p.entries.len(), p.total), (0, 6));
    let p = page(0, 0);
    assert_eq!((p.entries.len(), p.total), (0, 6));
}

#[test]
fn list_filters_with_search_syntax() {
    let conn = catalog();
    sample(&conn);
    let query = |q: &str| {
        list(
            &conn,
            &ListOptions {
                query: q.into(),
                ..Default::default()
            },
        )
        .unwrap()
    };
    let p = query("t:instant");
    assert_eq!(ids(&p), ["cs", "bolt-2xm", "bolt-m10"]);
    assert_eq!(p.total, 3);
    // Every printing matches, not one per card.
    assert_eq!(ids(&query("lightning")), ["bolt-2xm", "bolt-m10"]);
    assert_eq!(ids(&query("c:r -t:land e:2xm")), ["bolt-2xm"]);
    assert_eq!(ids(&query("  ")).len(), 6, "blank lists everything");
    assert_eq!(query("t:planeswalker").total, 0);
    assert!(matches!(
        list(
            &conn,
            &ListOptions {
                query: "function:removal".into(),
                ..Default::default()
            }
        ),
        Err(Error::Search(_))
    ));
}

#[test]
fn list_query_follows_search_visibility() {
    let conn = catalog();
    sample(&conn);
    // A Japanese printing, as an `all_cards` import stores it.
    conn.execute(
        "INSERT INTO cards (id, oracle_id, name, name_folded, lang, layout, set_code, set_name,
                            collector_number, rarity, released_at, type_line, is_default)
         VALUES ('bolt-ja', 'o-bolt', 'Lightning Bolt', 'lightningbolt', 'ja', 'normal',
                 'm10', 'M10', '146', 'common', '2009-07-17', 'Instant', 0)",
        [],
    )
    .unwrap();
    add(&conn, &Slot::new("bolt-ja"), 1).unwrap();
    let query = |q: &str| {
        list(
            &conn,
            &ListOptions {
                query: q.into(),
                limit: 100,
                ..Default::default()
            },
        )
        .unwrap()
    };
    assert_eq!(
        all(&conn)
            .iter()
            .find(|e| e.card_id == "bolt-ja")
            .unwrap()
            .lang,
        "ja"
    );
    assert!(!ids(&query("lightning")).contains(&"bolt-ja"));
    assert!(ids(&query("lightning lang:ja")).contains(&"bolt-ja"));
    assert_eq!(query("").total, 7);
}

#[test]
fn stats_totals() {
    let conn = catalog();
    assert_eq!(stats(&conn).unwrap(), Stats::default());
    sample(&conn);
    add(&conn, &slot("cs", Nonfoil, Lp, None), 1).unwrap();
    let s = stats(&conn).unwrap();
    assert_eq!(s.cards, 5, "bolt, guide, cs, elf, mountain");
    assert_eq!(s.printings, 6);
    assert_eq!(s.copies, 4 + 1 + 1 + 2 + 1 + 10 + 1);
    // 4×2 + 1×5 (foil) + 3 + 3×1; elf and mountain have no price.
    assert!((s.value_usd - 19.0).abs() < 1e-9, "{}", s.value_usd);
    // 4×1.5; the foil's isn't known.
    assert!((s.value_eur - 6.0).abs() < 1e-9, "{}", s.value_eur);
    conn.execute("UPDATE cards SET eur_foil = 4 WHERE id = 'bolt-2xm'", [])
        .unwrap();
    let s = stats(&conn).unwrap();
    assert!((s.value(Cardmarket) - 10.0).abs() < 1e-9, "{}", s.value_eur);
    assert_eq!(s.value(TcgPlayer), s.value_usd);
    // Deleted entries don't count.
    set_quantity(&conn, &Slot::new("mountain"), 0).unwrap();
    assert_eq!(stats(&conn).unwrap().copies, 10);
}

#[test]
fn owned_counts_by_oracle() {
    let conn = catalog();
    sample(&conn);
    add(&conn, &slot("bolt-m10", Nonfoil, Lp, Some("ja")), 2).unwrap();
    let counts = owned_counts(&conn, &["o-bolt", "o-cs", "o-krenko", "nope"]).unwrap();
    assert_eq!(
        counts,
        HashMap::from([("o-bolt".to_string(), 7), ("o-cs".to_string(), 2)])
    );
    assert!(owned_counts(&conn, &[]).unwrap().is_empty());
}

#[test]
fn entries_for_card_lists_every_printing() {
    let conn = catalog();
    sample(&conn);
    add(&conn, &slot("bolt-m10", Nonfoil, Lp, None), 1).unwrap();
    add(&conn, &foil("bolt-m10"), 1).unwrap();
    let got: Vec<(String, Finish, Condition)> = entries_for_card(&conn, "o-bolt")
        .unwrap()
        .into_iter()
        .map(|e| (e.card_id, e.finish, e.condition))
        .collect();
    assert_eq!(
        got,
        [
            ("bolt-2xm".into(), Foil, Nm),
            ("bolt-m10".into(), Nonfoil, Nm),
            ("bolt-m10".into(), Nonfoil, Lp),
            ("bolt-m10".into(), Foil, Nm),
        ]
    );
    assert!(entries_for_card(&conn, "o-krenko").unwrap().is_empty());
}

#[test]
fn unknown_finish_keys_are_skipped() {
    let conn = catalog();
    add(&conn, &Slot::new("cs"), 1).unwrap();
    conn.execute(
        "INSERT INTO collection_cards (id, card_id, oracle_id, finish, condition, lang,
                                       quantity, created_at, updated_at)
         VALUES ('future', 'cs', 'o-cs', 'galaxy', 'nm', 'en', 1, 1, 1)",
        params![],
    )
    .unwrap();
    let page = list(&conn, &ListOptions::default()).unwrap();
    assert_eq!((page.entries.len(), page.total), (1, 1));
    assert_eq!(entries_for_card(&conn, "o-cs").unwrap().len(), 1);
}

// ---------------------------------------------------------------------------
// Text import / export (use `decklist`)

#[test]
fn import_adds() {
    let conn = catalog();
    add(&conn, &Slot::new("bolt-m10"), 1).unwrap();
    let report = import_text(
        &conn,
        "4 Lightning Bolt (M10) 146\n\
         1 Lightning Bolt (M10) 146 *F*\n\
         2 Lightning Bolt (M10) 146\n\
         Sideboard\n\
         2 Counterspell\n\
         1 Not A Card\n",
        ImportMode::Add,
    )
    .unwrap();
    assert_eq!(report.cards_added, 9);
    assert_eq!(report.unresolved.len(), 1);
    assert_eq!(
        summary(&conn),
        [
            entry("cs", Nonfoil, Nm, "en", 2),
            entry("bolt-m10", Nonfoil, Nm, "en", 7),
            entry("bolt-m10", Foil, Nm, "en", 1),
        ]
    );
}

#[test]
fn import_replaces() {
    let conn = catalog();
    sample(&conn);
    add(&conn, &slot("bolt-m10", Nonfoil, Lp, None), 1).unwrap();
    let report = import_text(
        &conn,
        "3 Lightning Bolt (M10) 146\n1 Goblin Guide *E*\n",
        ImportMode::Replace,
    )
    .unwrap();
    assert_eq!(report.cards_added, 4);
    assert_eq!(
        summary(&conn),
        [
            entry("guide", Finish::Etched, Nm, "en", 1),
            entry("bolt-m10", Nonfoil, Nm, "en", 3),
        ]
    );
    // Others soft-deleted, kept slot updated in place.
    assert_eq!(raw_rows(&conn).iter().filter(|r| r.5).count(), 6);

    // A list without any cards isn't one to replace them with.
    let before = summary(&conn);
    for text in ["", "Name,Quantity\n", "4 No Such Card", "what"] {
        let replaced = import_text(&conn, text, ImportMode::Replace);
        assert!(matches!(replaced, Err(Error::NothingListed)), "{text}");
    }
    assert_eq!(summary(&conn), before);
}

#[test]
fn export_lists_printings_and_finishes() {
    let conn = catalog();
    sample(&conn);
    add(&conn, &slot("bolt-m10", Nonfoil, Lp, Some("ja")), 2).unwrap();
    let out = export_text(&conn, Style::Arena).unwrap();
    assert!(out.missing.is_empty());
    let text = &out.text;
    let pos = |s: &str| text.find(s).unwrap_or_else(|| panic!("{s} in {text}"));
    assert!(pos("Counterspell") < pos("Goblin Guide"));
    assert!(pos("Goblin Guide") < pos("Lightning Bolt"));
    assert!(pos("Llanowar Elves") < pos("Mountain"));
    assert!(text.contains("*F*"), "{text}");

    // Round trip: conditions and languages merge, finishes survive.
    let fresh = catalog();
    import_text(&fresh, text, ImportMode::Add).unwrap();
    assert_eq!(stats(&fresh).unwrap().copies, stats(&conn).unwrap().copies);
    let finishes = |c: &Connection| -> Vec<(String, Finish, u32)> {
        let mut v: Vec<_> = all(c)
            .into_iter()
            .map(|e| (e.card_id, e.finish, e.quantity))
            .collect();
        v.sort_by(|a, b| (&a.0, a.1).cmp(&(&b.0, b.1)));
        v
    };
    let mut expected = finishes(&conn);
    // The two bolt-m10 nonfoil piles (NM en ×4, LP ja ×2) become one.
    expected.retain(|e| !(e.0 == "bolt-m10" && e.2 == 2));
    for e in &mut expected {
        if e.0 == "bolt-m10" && e.1 == Nonfoil {
            e.2 = 6;
        }
    }
    assert_eq!(finishes(&fresh), expected);
}

/// Smoke test on the real catalog with a scratch user database:
/// `cargo test --release -p scrollrack-core collection_real_db -- --ignored --nocapture`.
#[test]
#[ignore]
fn collection_real_db() {
    let catalog = std::env::var("SCROLLRACK_DB")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|_| {
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data/scrollrack.sqlite")
        });
    if !catalog.exists() {
        eprintln!("no database at {}", catalog.display());
        return;
    }
    let dir = std::env::temp_dir().join(format!("scrollrack-coll-bench-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let conn = crate::db::open_user(dir.join("user.sqlite"), &catalog).unwrap();

    let ids: Vec<String> = conn
        .prepare("SELECT id FROM cards WHERE is_default = 1 ORDER BY id LIMIT 5000")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    let t = std::time::Instant::now();
    for id in &ids {
        add(&conn, &Slot::new(id.as_str()), 2).unwrap();
    }
    eprintln!("5000 add calls: {:?}", t.elapsed());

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
    for sort in [Sort::Name, Sort::Updated, Sort::Value, Sort::Set] {
        time(&format!("list {sort:?} 200"), &mut || {
            let p = list(
                &conn,
                &ListOptions {
                    sort,
                    ..Default::default()
                },
            )
            .unwrap();
            assert_eq!(p.total, 5000);
        });
    }
    for q in ["t:creature", "c:g cmc<=3", r#"o:"draw a card""#, "bolt"] {
        time(&format!("list query {q}"), &mut || {
            let p = list(
                &conn,
                &ListOptions {
                    query: q.into(),
                    ..Default::default()
                },
            )
            .unwrap();
            assert!(p.total <= 5000);
        });
    }
    time("stats", &mut || {
        stats(&conn).unwrap();
    });
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_csv_keeps_every_pile() {
    use Condition::{Damaged, LightlyPlayed, NearMint};
    let conn = catalog();
    let piles = [
        (slot("bolt-m10", Finish::Nonfoil, NearMint, None), 4),
        (slot("bolt-m10", Finish::Nonfoil, LightlyPlayed, None), 2),
        (slot("bolt-m10", Finish::Foil, NearMint, Some("ja")), 1),
        (slot("krenko", Finish::Etched, Damaged, Some("zhs")), 3),
    ];
    // The etched one isn't checked against the catalog: it has no finishes.
    for (slot, n) in &piles {
        add(&conn, slot, *n).unwrap();
    }
    let before = summary(&conn);
    let csv = export_text(&conn, Style::Csv).unwrap().text;
    assert_eq!(
        csv.lines().take(2).collect::<Vec<_>>(),
        [
            "Quantity,Name,Set code,Set name,Collector number,Foil,Condition,Language,Scryfall ID",
            "3,\"Krenko, Mob Boss\",DDT,DDT,52,etched,Damaged,zhs,krenko",
        ]
    );

    let fresh = catalog();
    let report = import_text(&fresh, &csv, ImportMode::Add).unwrap();
    assert_eq!(report.cards_added, 10);
    assert_eq!((report.inexact.len(), report.unresolved.len()), (0, 0));
    assert_eq!(summary(&fresh), before);
    // Again, on top; and instead.
    import_text(&fresh, &csv, ImportMode::Add).unwrap();
    assert_eq!(stats(&fresh).unwrap().copies, 20);
    import_text(&fresh, &csv, ImportMode::Replace).unwrap();
    assert_eq!(summary(&fresh), before);

    // The other formats still have one line for all of a finish.
    let arena = export_text(&conn, Style::Arena).unwrap().text;
    assert!(arena.contains("\n6 Lightning Bolt (M10) 146\n"), "{arena}");
}

#[test]
fn a_named_language_is_the_same_pile_as_none() {
    let conn = catalog();
    let csv = "Quantity,Name,Language\n1,Counterspell,English\n2,Counterspell,\n";
    import_text(&conn, csv, ImportMode::Add).unwrap();
    assert_eq!(
        summary(&conn),
        [entry("cs", Finish::Nonfoil, Condition::NearMint, "en", 3)]
    );
}
