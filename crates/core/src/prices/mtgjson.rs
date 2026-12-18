//! Downloading and streaming MTGJSON's price files.
//!
//! `AllPrices.json` is ~1.5 GB uncompressed, a single object:
//!
//! ```json
//! {"meta": {"date": "2026-12-09", ...},
//!  "data": {"<mtgjson uuid>": {
//!     "paper": {"tcgplayer":  {"retail": {"normal": {"2026-12-09": 1.23, ...},
//!                                         "foil": {...}, "etched": {...}},
//!                              "buylist": {...}, "currency": "USD"},
//!               "cardmarket": {...}, "cardkingdom": {...}, ...},
//!     "mtgo":  {"cardhoarder": {"retail": {"normal": {...}}}}}}}
//! ```
//!
//! It is parsed with a serde visitor that handles one card at a time and
//! writes it to SQLite straight away, so memory stays flat. Providers,
//! buylists and finishes we don't keep are skipped without allocating.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use flate2::bufread::MultiGzDecoder;
use liblzma::bufread::XzDecoder;
use rusqlite::{Connection, Transaction, params};
use serde::Deserialize;
use serde::de::{self, DeserializeSeed, Deserializer, IgnoredAny, MapAccess, Visitor};

use super::{Files, ImportStats, encode, merge, stored};
use crate::catalog::Error;
use crate::date;
use crate::model::{Currency, Finish};

const BASE_URL: &str = "https://mtgjson.com/api/v5";
// xz rather than gzip: ~60 MB instead of ~165 MB to download, for about
// two extra seconds of decompression (1.2 GB of JSON: 2.9 s vs 1.3 s).
const PRICES_FILE: &str = "AllPrices.json.xz";
const IDS_FILE: &str = "csv/cardIdentifiers.csv.xz";
/// Local file name prefixes; the date and extension follow.
const PRICES_PREFIX: &str = "mtgjson-AllPrices-";
const IDS_PREFIX: &str = "mtgjson-cardIdentifiers-";
const BUF_SIZE: usize = 1 << 20;

pub(super) fn download(dest_dir: &Path) -> Result<Files, Error> {
    let stamp = date::format_ymd(date::today()).replace('-', "");
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_connect(Some(Duration::from_secs(30)))
        .timeout_recv_response(Some(Duration::from_secs(60)))
        .build()
        .into();
    fs::create_dir_all(dest_dir)?;
    let identifiers = fetch_daily(
        &agent,
        &format!("{BASE_URL}/{IDS_FILE}"),
        dest_dir,
        IDS_PREFIX,
        &stamp,
        ".csv.xz",
    )?;
    let prices = fetch_daily(
        &agent,
        &format!("{BASE_URL}/{PRICES_FILE}"),
        dest_dir,
        PRICES_PREFIX,
        &stamp,
        ".json.xz",
    )?;
    Ok(Files {
        prices,
        identifiers,
    })
}

/// Download `url` to `<prefix><stamp><ext>` unless it already exists, then
/// remove older files with the same prefix.
fn fetch_daily(
    agent: &ureq::Agent,
    url: &str,
    dir: &Path,
    prefix: &str,
    stamp: &str,
    ext: &str,
) -> Result<PathBuf, Error> {
    let name = format!("{prefix}{stamp}{ext}");
    let dest = dir.join(&name);
    if !dest.is_file() {
        let tmp = dir.join(format!("{name}.part"));
        if let Err(e) = crate::catalog::fetch_to(agent, url, &tmp) {
            let _ = fs::remove_file(&tmp);
            return Err(e);
        }
        fs::rename(&tmp, &dest)?;
    }
    if let Ok(entries) = fs::read_dir(dir) {
        for entry in entries.flatten() {
            let file = entry.file_name();
            let Some(file) = file.to_str() else { continue };
            if file.starts_with(prefix) && file != name {
                let _ = fs::remove_file(entry.path());
            }
        }
    }
    Ok(dest)
}

const GZIP_MAGIC: &[u8] = &[0x1f, 0x8b];
const XZ_MAGIC: &[u8] = &[0xfd, b'7', b'z', b'X', b'Z', 0x00];

/// Open a file for reading, decompressing it if it is xz or gzip (detected
/// by content, not name).
pub(super) fn open(path: &Path) -> Result<Box<dyn BufRead>, Error> {
    let mut file = BufReader::with_capacity(BUF_SIZE, File::open(path)?);
    let head = file.fill_buf()?;
    Ok(if head.starts_with(XZ_MAGIC) {
        Box::new(BufReader::with_capacity(
            BUF_SIZE,
            XzDecoder::new_multi_decoder(file),
        ))
    } else if head.starts_with(GZIP_MAGIC) {
        Box::new(BufReader::with_capacity(
            BUF_SIZE,
            MultiGzDecoder::new(file),
        ))
    } else {
        Box::new(file)
    })
}

/// MTGJSON uuid → Scryfall id, from `cardIdentifiers.csv`, keeping only
/// Scryfall ids in `keep`.
pub(super) fn read_identifiers(
    reader: impl BufRead,
    keep: &HashSet<String>,
) -> Result<HashMap<String, String>, Error> {
    let mut lines = reader.lines();
    let header = lines
        .next()
        .transpose()?
        .ok_or_else(|| Error::Format("empty MTGJSON identifiers file".into()))?;
    let columns: Vec<&str> = header.trim_end().split(',').collect();
    let col = |name: &str| {
        columns.iter().position(|c| *c == name).ok_or_else(|| {
            Error::Format(format!("MTGJSON identifiers file has no `{name}` column"))
        })
    };
    let (uuid_col, scryfall_col) = (col("uuid")?, col("scryfallId")?);
    let mut map = HashMap::new();
    for line in lines {
        let line = line?;
        // Ids never contain commas or quotes, and the id columns come
        // first, so a plain split finds them.
        let fields: Vec<&str> = line.trim_end().split(',').collect();
        let (Some(uuid), Some(scryfall)) = (fields.get(uuid_col), fields.get(scryfall_col)) else {
            continue;
        };
        if !uuid.is_empty() && keep.contains(*scryfall) {
            map.insert((*uuid).to_string(), (*scryfall).to_string());
        }
    }
    Ok(map)
}

pub(super) fn import(conn: &mut Connection, files: &Files) -> Result<ImportStats, Error> {
    let tx = conn.transaction()?;
    let catalog: HashSet<String> = tx
        .prepare("SELECT id FROM cards")?
        .query_map([], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    if catalog.is_empty() {
        return Err(Error::EmptyCatalog);
    }
    let ids = read_identifiers(open(&files.identifiers)?, &catalog)?;
    let stats = import_prices(&tx, open(&files.prices)?, &ids)?;
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    {
        let mut meta =
            tx.prepare_cached("INSERT OR REPLACE INTO meta (key, value) VALUES (?1, ?2)")?;
        meta.execute(params!["prices.source_date", stats.source_date])?;
        meta.execute(params!["prices.imported_at", now.to_string()])?;
    }
    tx.commit()?;
    let _ = conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()));
    Ok(stats)
}

/// Stream `AllPrices.json` from `reader` into `price_history`.
pub(super) fn import_prices(
    tx: &Transaction,
    reader: impl Read,
    ids: &HashMap<String, String>,
) -> Result<ImportStats, Error> {
    let mut sink = Sink {
        tx,
        ids,
        stats: ImportStats::default(),
        written: HashSet::new(),
        error: None,
    };
    let mut de = serde_json::Deserializer::from_reader(reader);
    let result = RootSeed(&mut sink)
        .deserialize(&mut de)
        .and_then(|()| de.end());
    // A database error inside the visitor surfaces as a JSON error; report
    // the original.
    if let Some(e) = sink.error.take() {
        return Err(e);
    }
    result?;
    sink.stats.series = sink.written.len();
    sink.stats.cards = sink
        .written
        .iter()
        .map(|(id, _, _)| id)
        .collect::<HashSet<_>>()
        .len();
    Ok(sink.stats)
}

struct Sink<'a, 'conn> {
    tx: &'a Transaction<'conn>,
    ids: &'a HashMap<String, String>,
    stats: ImportStats,
    /// Series written. A set, since MTGJSON can map two uuids to one
    /// Scryfall id.
    written: HashSet<(String, Currency, Finish)>,
    error: Option<Error>,
}

impl Sink<'_, '_> {
    fn card(&mut self, uuid: &str, prices: CardPrices) -> Result<(), Error> {
        let Some(card_id) = self.ids.get(uuid) else {
            self.stats.skipped += 1;
            return Ok(());
        };
        let mut select = self.tx.prepare_cached(
            "SELECT first_day, prices FROM price_history
             WHERE card_id = ?1 AND currency = ?2 AND finish = ?3",
        )?;
        let mut upsert = self.tx.prepare_cached(
            "INSERT OR REPLACE INTO price_history (card_id, currency, finish, first_day, prices)
             VALUES (?1, ?2, ?3, ?4, ?5)",
        )?;
        for (currency, finish, days) in prices.series() {
            if days.is_empty() {
                continue;
            }
            let old = stored(&mut select, card_id, currency, finish)?;
            let Some((first, merged)) = merge(old, days) else {
                continue;
            };
            upsert.execute(params![
                card_id,
                currency.as_str(),
                finish.as_str(),
                first,
                encode(&merged)
            ])?;
            self.written.insert((card_id.clone(), currency, finish));
        }
        Ok(())
    }
}

/// One kept series of a card: currency, finish and (day, price) pairs.
pub(super) type Series<'a> = (Currency, Finish, &'a [(i32, f64)]);

/// The part of one card's MTGJSON prices that we keep.
#[derive(Deserialize, Default)]
pub(super) struct CardPrices {
    paper: Option<Paper>,
    mtgo: Option<Mtgo>,
}

#[derive(Deserialize, Default)]
struct Paper {
    tcgplayer: Option<Provider>,
    cardmarket: Option<Provider>,
}

#[derive(Deserialize, Default)]
struct Mtgo {
    cardhoarder: Option<Provider>,
}

#[derive(Deserialize, Default)]
struct Provider {
    retail: Option<Finishes>,
}

#[derive(Deserialize, Default)]
struct Finishes {
    #[serde(default)]
    normal: Days,
    #[serde(default)]
    foil: Days,
    #[serde(default)]
    etched: Days,
}

impl CardPrices {
    /// (currency, finish, days) for every series we keep.
    pub(super) fn series(&self) -> Vec<Series<'_>> {
        let paper = self.paper.as_ref();
        let providers = [
            (Currency::Usd, paper.and_then(|p| p.tcgplayer.as_ref())),
            (Currency::Eur, paper.and_then(|p| p.cardmarket.as_ref())),
            (
                Currency::Tix,
                self.mtgo.as_ref().and_then(|m| m.cardhoarder.as_ref()),
            ),
        ];
        let mut out = Vec::new();
        for (currency, provider) in providers {
            let Some(retail) = provider.and_then(|p| p.retail.as_ref()) else {
                continue;
            };
            out.push((currency, Finish::Nonfoil, retail.normal.0.as_slice()));
            out.push((currency, Finish::Foil, retail.foil.0.as_slice()));
            out.push((currency, Finish::Etched, retail.etched.0.as_slice()));
        }
        out
    }
}

/// A `{"YYYY-MM-DD": price, ...}` map, as (day, price) pairs. Days that
/// don't parse and null prices are dropped.
#[derive(Default)]
struct Days(Vec<(i32, f64)>);

impl<'de> Deserialize<'de> for Days {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = Days;
            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("a map of dates to prices")
            }
            fn visit_unit<E: de::Error>(self) -> Result<Days, E> {
                Ok(Days::default())
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Days, A::Error> {
                let mut out = Vec::new();
                while let Some(DayKey(day)) = map.next_key()? {
                    let price: Option<f64> = map.next_value()?;
                    if let (Some(day), Some(price)) = (day, price) {
                        out.push((day, price));
                    }
                }
                Ok(Days(out))
            }
        }
        d.deserialize_any(V)
    }
}

/// A date key, parsed without allocating.
struct DayKey(Option<i32>);

impl<'de> Deserialize<'de> for DayKey {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl Visitor<'_> for V {
            type Value = DayKey;
            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("a YYYY-MM-DD date")
            }
            fn visit_str<E: de::Error>(self, s: &str) -> Result<DayKey, E> {
                Ok(DayKey(date::parse_ymd(s)))
            }
        }
        d.deserialize_str(V)
    }
}

/// The top-level object: reads `meta.date` and streams `data`.
struct RootSeed<'s, 'a, 'conn>(&'s mut Sink<'a, 'conn>);

impl<'de> DeserializeSeed<'de> for RootSeed<'_, '_, '_> {
    type Value = ();
    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<(), D::Error> {
        d.deserialize_map(self)
    }
}

impl<'de> Visitor<'de> for RootSeed<'_, '_, '_> {
    type Value = ();
    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("an MTGJSON AllPrices object")
    }
    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<(), A::Error> {
        #[derive(Deserialize)]
        struct Meta {
            #[serde(default)]
            date: String,
        }
        let mut saw_data = false;
        while let Some(key) = map.next_key::<String>()? {
            match key.as_str() {
                "meta" => self.0.stats.source_date = map.next_value::<Meta>()?.date,
                "data" => {
                    map.next_value_seed(DataSeed(self.0))?;
                    saw_data = true;
                }
                _ => {
                    map.next_value::<IgnoredAny>()?;
                }
            }
        }
        if saw_data {
            Ok(())
        } else {
            Err(de::Error::custom(
                "not an MTGJSON AllPrices file (no `data`)",
            ))
        }
    }
}

/// The `data` object: one card per entry, written as it is parsed.
struct DataSeed<'s, 'a, 'conn>(&'s mut Sink<'a, 'conn>);

impl<'de> DeserializeSeed<'de> for DataSeed<'_, '_, '_> {
    type Value = ();
    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<(), D::Error> {
        d.deserialize_map(self)
    }
}

impl<'de> Visitor<'de> for DataSeed<'_, '_, '_> {
    type Value = ();
    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("a map of card ids to prices")
    }
    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<(), A::Error> {
        while let Some(uuid) = map.next_key::<String>()? {
            let prices: CardPrices = map.next_value()?;
            if let Err(e) = self.0.card(&uuid, prices) {
                let message = e.to_string();
                self.0.error = Some(e);
                return Err(de::Error::custom(message));
            }
        }
        Ok(())
    }
}
