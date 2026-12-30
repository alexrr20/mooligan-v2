//! Price history per printing, from [MTGJSON](https://mtgjson.com).
//!
//! Scryfall's bulk data only has today's prices. MTGJSON publishes the last
//! 90 days of daily prices for every printing (`AllPrices`), plus a map from
//! its own card ids to Scryfall ids (`cardIdentifiers.csv`). [`download`]
//! fetches both and [`import`] merges them into the catalog's
//! `price_history` table, so running it every few weeks keeps extending the
//! history past 90 days. [`history`] reads one printing's series back.
//!
//! The series kept match what Scryfall shows: USD from TCGplayer, EUR from
//! Cardmarket and TIX from Cardhoarder, each as retail prices per finish.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use rusqlite::{Connection, OptionalExtension as _, params};

use crate::catalog::Error;
use crate::model::{Currency, Finish};

mod changes;
pub(crate) mod mtgjson;

pub use changes::{Change, Changes, changes};

#[cfg(test)]
mod tests;

/// One day's price.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PricePoint {
    /// Days since 1970-01-01, see [`crate::date`].
    pub day: i32,
    pub price: f64,
}

/// The price history of one printing in one currency and finish.
#[derive(Debug, Clone, PartialEq)]
pub struct PriceSeries {
    pub currency: Currency,
    pub finish: Finish,
    /// Oldest first; days without a price are left out.
    pub points: Vec<PricePoint>,
}

/// The two MTGJSON files an import reads.
#[derive(Debug, Clone)]
pub struct Files {
    /// `AllPrices.json`, optionally xz- or gzip-compressed.
    pub prices: PathBuf,
    /// `cardIdentifiers.csv`, optionally xz- or gzip-compressed.
    pub identifiers: PathBuf,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ImportStats {
    /// Printings in the catalog that got at least one series.
    pub cards: usize,
    /// Series (printing × currency × finish) written.
    pub series: usize,
    /// MTGJSON cards skipped: no Scryfall id, or not in the catalog.
    pub skipped: usize,
    /// The date MTGJSON built the file (`YYYY-MM-DD`), from its `meta`.
    pub source_date: String,
}

/// Download today's `AllPrices.json.xz` (~50 MB) and
/// `cardIdentifiers.csv.xz` (~11 MB) from MTGJSON into `dest_dir`.
///
/// Files are named with today's UTC date and reused if they already exist,
/// so running twice in a day downloads nothing. Older copies are removed
/// after a successful download.
pub fn download(dest_dir: &Path) -> Result<Files, Error> {
    mtgjson::download(dest_dir)
}

/// Merge MTGJSON price files into `price_history`.
///
/// Only printings present in the catalog are kept, so import the catalog
/// first. For each series, days in the file replace stored days and older
/// stored days are kept. Runs in one transaction. Also writes the `meta`
/// rows `prices.source_date` and `prices.imported_at`.
pub fn import(conn: &mut Connection, files: &Files) -> Result<ImportStats, Error> {
    mtgjson::import(conn, files)
}

/// Every stored price series of printing `card_id`, ordered by currency
/// (USD, EUR, TIX) then finish (nonfoil, foil, etched). Empty if there is
/// no history (or no `price_history` import yet).
pub fn history(conn: &Connection, card_id: &str) -> rusqlite::Result<Vec<PriceSeries>> {
    let mut stmt = conn.prepare_cached(
        "SELECT currency, finish, first_day, prices FROM price_history WHERE card_id = ?1",
    )?;
    let mut out = stmt
        .query_map([card_id], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, i32>(2)?,
                r.get::<_, Vec<u8>>(3)?,
            ))
        })?
        .filter_map(|row| {
            let (currency, finish, first_day, blob) = match row {
                Ok(row) => row,
                Err(e) => return Some(Err(e)),
            };
            let currency = Currency::from_key(&currency)?;
            let finish = Finish::from_key(&finish)?;
            let points = decode(&blob)
                .into_iter()
                .enumerate()
                .filter_map(|(i, cents)| {
                    Some(PricePoint {
                        day: first_day + i as i32,
                        price: f64::from(cents?) / 100.,
                    })
                })
                .collect::<Vec<_>>();
            (!points.is_empty()).then_some(Ok(PriceSeries {
                currency,
                finish,
                points,
            }))
        })
        .collect::<rusqlite::Result<Vec<_>>>()?;
    out.sort_by_key(|s| (s.currency, s.finish));
    Ok(out)
}

/// Largest storable price in cents (keeps deltas within `i64` easily).
const MAX_CENTS: u32 = u32::MAX - 1;

/// Decode a stored series (see `SCHEMA_V4` in [`crate::db`]): one varint
/// per day, `0` for no price, otherwise `zigzag(cents - previous cents) + 1`
/// where "previous" is the last day that had a price (0 at the start).
/// Corrupt data ends the series early rather than failing.
fn decode(blob: &[u8]) -> Vec<Option<u32>> {
    let mut out = Vec::with_capacity(blob.len());
    let mut prev: i64 = 0;
    let mut bytes = blob.iter();
    'days: loop {
        let mut v: u64 = 0;
        let mut shift = 0;
        loop {
            let Some(&b) = bytes.next() else {
                break 'days;
            };
            if shift > 63 {
                break 'days;
            }
            v |= u64::from(b & 0x7f) << shift;
            shift += 7;
            if b & 0x80 == 0 {
                break;
            }
        }
        if v == 0 {
            out.push(None);
            continue;
        }
        let z = v - 1;
        let delta = (z >> 1) as i64 ^ -((z & 1) as i64);
        prev += delta;
        match u32::try_from(prev) {
            Ok(cents) => out.push(Some(cents)),
            Err(_) => break,
        }
    }
    out
}

fn encode(days: &[Option<u32>]) -> Vec<u8> {
    let mut out = Vec::with_capacity(days.len());
    let mut prev: i64 = 0;
    for day in days {
        let v = match day {
            None => 0,
            Some(cents) => {
                let delta = i64::from(*cents) - prev;
                prev = i64::from(*cents);
                ((delta << 1) ^ (delta >> 63)) as u64 + 1
            }
        };
        let mut v = v;
        while v >= 0x80 {
            out.push((v as u8) | 0x80);
            v >>= 7;
        }
        out.push(v as u8);
    }
    out
}

/// A price as stored: whole cents. `None` for prices that can't be stored
/// (negative, not finite, or too large).
fn to_cents(price: f64) -> Option<u32> {
    let cents = (price * 100.).round();
    (cents.is_finite() && cents >= 0. && cents <= f64::from(MAX_CENTS)).then_some(cents as u32)
}

/// Merge `new` (day, price) pairs into a stored series, returning the new
/// `(first_day, days)`. New prices win on days both have.
fn merge(
    old: Option<(i32, Vec<Option<u32>>)>,
    new: &[(i32, f64)],
) -> Option<(i32, Vec<Option<u32>>)> {
    let mut by_day: HashMap<i32, u32> = HashMap::new();
    if let Some((first, days)) = &old {
        for (i, cents) in days.iter().enumerate() {
            if let Some(c) = cents {
                by_day.insert(first + i as i32, *c);
            }
        }
    }
    for &(day, price) in new {
        if let Some(c) = to_cents(price) {
            by_day.insert(day, c);
        }
    }
    let first = *by_day.keys().min()?;
    let last = *by_day.keys().max()?;
    let mut days = vec![None; (last - first + 1) as usize];
    for (day, cents) in by_day {
        days[(day - first) as usize] = Some(cents);
    }
    Some((first, days))
}

/// Read one stored series for merging.
fn stored(
    stmt: &mut rusqlite::CachedStatement<'_>,
    card_id: &str,
    currency: Currency,
    finish: Finish,
) -> rusqlite::Result<Option<(i32, Vec<Option<u32>>)>> {
    stmt.query_row(params![card_id, currency.as_str(), finish.as_str()], |r| {
        let first: i32 = r.get(0)?;
        let blob: Vec<u8> = r.get(1)?;
        Ok((first, decode(&blob)))
    })
    .optional()
}
