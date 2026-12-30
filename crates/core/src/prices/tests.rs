use std::collections::{HashMap, HashSet};
use std::io::Write as _;
use std::path::{Path, PathBuf};

use flate2::Compression;
use flate2::write::GzEncoder;
use rusqlite::Connection;

use super::*;
use crate::{catalog, date, db};

const CARD_A: &str = "00000000-0000-0000-0000-000000000001";
const CARD_B: &str = "00000000-0000-0000-0000-000000000002";

fn catalog_conn() -> Connection {
    let mut conn = db::open_in_memory().unwrap();
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/scryfall_sample.json");
    catalog::import_file(&mut conn, &fixture).unwrap();
    conn
}

fn day(s: &str) -> i32 {
    date::parse_ymd(s).unwrap()
}

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("scrollrack-prices-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn write_xz(path: &Path, text: &str) {
    let mut xz = liblzma::write::XzEncoder::new(std::fs::File::create(path).unwrap(), 1);
    xz.write_all(text.as_bytes()).unwrap();
    xz.finish().unwrap();
}

fn write_gz(path: &Path, text: &str) {
    let mut gz = GzEncoder::new(std::fs::File::create(path).unwrap(), Compression::fast());
    gz.write_all(text.as_bytes()).unwrap();
    gz.finish().unwrap();
}

const IDS_CSV: &str = "\
uuid,scryfallId,scryfallOracleId,mcmId
u-a,00000000-0000-0000-0000-000000000001,o1,1
u-b,00000000-0000-0000-0000-000000000002,o2,2
u-gone,ffffffff-ffff-ffff-ffff-ffffffffffff,o3,3
u-none,,o4,4
";

fn all_prices(date: &str, data: &str) -> String {
    format!(r#"{{"meta":{{"date":"{date}","version":"5.3.0"}},"data":{{{data}}}}}"#)
}

#[test]
fn encodes_and_merges() {
    assert_eq!(to_cents(1.234), Some(123));
    assert_eq!(to_cents(-1.), None);
    assert_eq!(to_cents(f64::NAN), None);
    let days = [
        Some(5),
        None,
        Some(7),
        Some(7),
        Some(0),
        Some(MAX_CENTS),
        Some(3),
        None,
    ];
    assert_eq!(decode(&encode(&days)), days);
    // Steady prices take one byte a day.
    assert_eq!(encode(&[Some(120), Some(120), Some(121), None]).len(), 5);
    // Truncated data ends the series instead of failing.
    assert_eq!(decode(&[0x03, 0x80]), vec![Some(1)]);

    // Old days kept, overlapping days replaced, gaps stay empty.
    let old = Some((10, vec![Some(100), None, Some(300)]));
    let (first, days) = merge(old, &[(12, 3.5), (14, 5.)]).unwrap();
    assert_eq!(first, 10);
    assert_eq!(days, vec![Some(100), None, Some(350), None, Some(500)]);
    // New data before the stored range moves the start back.
    let (first, days) = merge(Some((10, vec![Some(1)])), &[(8, 0.02)]).unwrap();
    assert_eq!((first, days), (8, vec![Some(2), None, Some(1)]));
    assert_eq!(merge(None, &[]), None);
    assert_eq!(merge(None, &[(1, -5.)]), None);
}

#[test]
fn reads_identifiers_for_catalog_cards_only() {
    let keep: HashSet<String> = [CARD_A, CARD_B].map(String::from).into();
    let ids = mtgjson::read_identifiers(IDS_CSV.as_bytes(), &keep).unwrap();
    let expected: HashMap<String, String> = [("u-a", CARD_A), ("u-b", CARD_B)]
        .map(|(u, s)| (u.to_string(), s.to_string()))
        .into();
    assert_eq!(ids, expected);

    let err = mtgjson::read_identifiers("uuid,other\n".as_bytes(), &keep).unwrap_err();
    assert!(err.to_string().contains("scryfallId"), "{err}");
}

#[test]
fn imports_and_reads_history() {
    let mut conn = catalog_conn();
    let dir = temp_dir("import");
    let files = Files {
        // xz like the download; the identifiers stay gzipped to cover
        // local gzip files too (and `rejects_…` covers plain files).
        prices: dir.join("prices.json.xz"),
        identifiers: dir.join("ids.csv.gz"),
    };
    write_gz(&files.identifiers, IDS_CSV);
    let data = r#"
        "u-a": {
            "paper": {
                "tcgplayer": {
                    "buylist": {"normal": {"2026-12-01": 0.5}},
                    "retail": {
                        "normal": {"2026-12-01": 1.0, "2026-12-03": 1.5, "bad-date": 9.0},
                        "foil": {"2026-12-02": 4.25}
                    },
                    "currency": "USD"
                },
                "cardkingdom": {"retail": {"normal": {"2026-12-01": 99.0}}},
                "cardmarket": {"retail": {"normal": {"2026-12-01": 0.8}}, "currency": "EUR"}
            },
            "mtgo": {"cardhoarder": {"retail": {"normal": {"2026-12-01": 0.02}}}}
        },
        "u-b": {"paper": {"tcgplayer": {"retail": {"normal": null, "foil": {}}}}},
        "u-gone": {"paper": {"tcgplayer": {"retail": {"normal": {"2026-12-01": 1.0}}}}},
        "u-unknown": {"paper": {}}
    "#;
    write_xz(&files.prices, &all_prices("2026-12-03", data));

    let stats = import(&mut conn, &files).unwrap();
    assert_eq!(
        stats,
        ImportStats {
            cards: 1,
            series: 4,
            skipped: 2,
            source_date: "2026-12-03".into(),
        }
    );

    let history = history(&conn, CARD_A).unwrap();
    let keys: Vec<_> = history.iter().map(|s| (s.currency, s.finish)).collect();
    assert_eq!(
        keys,
        [
            (Currency::Usd, Finish::Nonfoil),
            (Currency::Usd, Finish::Foil),
            (Currency::Eur, Finish::Nonfoil),
            (Currency::Tix, Finish::Nonfoil),
        ]
    );
    // Card Kingdom and buylist prices are ignored; the missing day is a gap.
    assert_eq!(
        history[0].points,
        [
            PricePoint {
                day: day("2026-12-01"),
                price: 1.0
            },
            PricePoint {
                day: day("2026-12-03"),
                price: 1.5
            },
        ]
    );
    assert!(super::history(&conn, CARD_B).unwrap().is_empty());

    // A later file extends the history and overrides overlapping days.
    let data = r#""u-a": {"paper": {"tcgplayer": {"retail": {"normal": {"2026-12-03": 2.0, "2026-12-04": 2.5}}}}}"#;
    write_xz(&files.prices, &all_prices("2026-12-04", data));
    import(&mut conn, &files).unwrap();
    let usd = &super::history(&conn, CARD_A).unwrap()[0];
    let prices: Vec<f64> = usd.points.iter().map(|p| p.price).collect();
    assert_eq!(prices, [1.0, 2.0, 2.5]);
    let source: String = conn
        .query_row(
            "SELECT value FROM meta WHERE key = 'prices.source_date'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(source, "2026-12-04");

    // A catalog re-import keeps the history.
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/scryfall_sample.json");
    catalog::import_file(&mut conn, &fixture).unwrap();
    assert_eq!(super::history(&conn, CARD_A).unwrap().len(), 4);

    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn rejects_non_price_files_and_empty_catalog() {
    let dir = temp_dir("reject");
    let files = Files {
        prices: dir.join("prices.json"),
        identifiers: dir.join("ids.csv"),
    };
    std::fs::write(&files.identifiers, IDS_CSV).unwrap();
    std::fs::write(&files.prices, r#"{"meta": {"date": "2026-12-01"}}"#).unwrap();

    let mut empty = db::open_in_memory().unwrap();
    assert!(matches!(
        import(&mut empty, &files),
        Err(catalog::Error::EmptyCatalog)
    ));

    let mut conn = catalog_conn();
    let err = import(&mut conn, &files).unwrap_err();
    assert!(err.to_string().contains("no `data`"), "{err}");
    let _ = std::fs::remove_dir_all(dir);
}
