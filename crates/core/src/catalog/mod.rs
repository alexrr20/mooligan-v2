//! Scryfall bulk data: download and import into the local catalog.
//!
//! - [`download`] fetches the bulk-data index from the Scryfall API and streams
//!   the chosen bulk file to disk.
//! - [`import_file`] streams a bulk JSON file (hundreds of MB for
//!   `default_cards`) into SQLite without ever holding the whole file in memory,
//!   then computes the catalog-wide derived data (`is_default`, `new_*`,
//!   `oracle_stats`).
//! - [`download_sets`] / [`import_sets`] fetch and load Scryfall's set list
//!   into the `sets` table, independently of the cards.

use std::path::{Path, PathBuf};

use rusqlite::{Connection, OptionalExtension as _, Transaction};

use crate::date;

mod derive;
mod download;
mod import;
mod reminder;
mod scryfall;
mod sets;

pub(crate) use download::{FILE_TIMEOUT, fetch_to};

#[cfg(test)]
mod tests;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("database error: {0}")]
    Db(#[from] rusqlite::Error),
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("HTTP error: {0}")]
    Http(#[from] ureq::Error),
    #[error("invalid JSON: {0}")]
    Json(#[from] serde_json::Error),
    #[error("invalid JSON on line {line}: {source}")]
    JsonLine {
        line: usize,
        source: serde_json::Error,
    },
    #[error("not a Scryfall bulk file: {0}")]
    Format(String),
    #[error("Scryfall bulk-data index has no `{0}` entry")]
    BulkTypeNotFound(&'static str),
    #[error("Scryfall bulk-data entry `{0}` has no download URI")]
    NoDownloadUri(&'static str),
    #[error("the card catalog is empty; import it first")]
    EmptyCatalog,
}

/// How far a download is.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Bytes {
    pub done: u64,
    /// `None` if the server doesn't say.
    pub total: Option<u64>,
}

/// Which Scryfall bulk file to use.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BulkKind {
    /// Every printing in English (or the only language it was printed in).
    DefaultCards,
    /// One printing per Oracle card. Much smaller; handy for testing.
    OracleCards,
    /// Every printing in every language. Several GB uncompressed; the
    /// translations are stored with `is_default = 0`.
    AllCards,
}

impl BulkKind {
    /// The `type` of this bulk file in Scryfall's bulk-data index.
    pub fn scryfall_type(self) -> &'static str {
        match self {
            BulkKind::DefaultCards => "default_cards",
            BulkKind::OracleCards => "oracle_cards",
            BulkKind::AllCards => "all_cards",
        }
    }

    /// The kind of a file by the name [`download`] gave it.
    pub fn of_file(name: &str) -> Option<BulkKind> {
        let all = [
            BulkKind::DefaultCards,
            BulkKind::OracleCards,
            BulkKind::AllCards,
        ];
        let (kind, _) = name.split_once('-')?;
        all.into_iter().find(|k| k.scryfall_type() == kind)
    }
}

/// Note in `meta` that something was imported just now, as part of the import.
pub(crate) fn note_import(tx: &Transaction, key: &str) -> rusqlite::Result<()> {
    tx.execute(
        "INSERT OR REPLACE INTO meta (key, value) VALUES (?1, ?2)",
        [key, &crate::refresh::now().to_string()],
    )?;
    Ok(())
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ImportStats {
    pub cards: usize,
    pub faces: usize,
    /// Rows written to `card_images` (cards with at least one image URL).
    pub images: usize,
    /// Legality entries dropped because their format is not in
    /// [`crate::model::format::ALL`]. The distinct keys are stored in the
    /// `catalog.unknown_formats` meta row.
    pub unknown_formats: usize,
}

/// How old a catalog is and what it has.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Info {
    /// When the cards were imported, in days since 1970-01-01.
    pub imported_day: Option<i32>,
    /// The day the price history was last extended to, likewise.
    pub prices_day: Option<i32>,
    /// Whether any card has a foil price on Cardmarket. None does after an
    /// upgrade, until the cards are imported again.
    pub eur_foils: bool,
}

pub fn info(conn: &Connection) -> rusqlite::Result<Info> {
    let meta = |key: &str| -> rusqlite::Result<Option<String>> {
        conn.query_row("SELECT value FROM meta WHERE key = ?1", [key], |r| r.get(0))
            .optional()
    };
    let imported_at = meta("catalog.imported_at")?.and_then(|s| s.parse::<i64>().ok());
    Ok(Info {
        imported_day: imported_at.and_then(|s| i32::try_from(s.div_euclid(86_400)).ok()),
        prices_day: meta("prices.source_date")?.and_then(|day| date::parse_ymd(&day)),
        eur_foils: conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM cards WHERE eur_foil IS NOT NULL)",
            [],
            |r| r.get(0),
        )?,
    })
}

/// Download the latest bulk file of `kind` into `dest_dir`, returning its path.
///
/// Scryfall now serves bulk data as gzipped JSON Lines; that file is stored
/// as-is (`<type>-<updated_at>.jsonl.gz`). If the index only offers the legacy
/// JSON array it is stored as `<type>-<updated_at>.json`. If the file already
/// exists the download is skipped. Older files of the same kind in `dest_dir` are removed
/// after a successful download.
pub fn download(kind: BulkKind, dest_dir: &Path) -> Result<PathBuf, Error> {
    let file = download::download(kind, None, dest_dir, &mut |_| {})?;
    Ok(file.expect("only a file there is already is left out"))
}

/// Like [`download`], unless the latest file is still the one called `have`.
/// Tells `progress` how far it is.
pub fn download_newer(
    kind: BulkKind,
    have: Option<&str>,
    dest_dir: &Path,
    progress: &mut dyn FnMut(Bytes),
) -> Result<Option<PathBuf>, Error> {
    download::download(kind, have, dest_dir, progress)
}

/// Replace the catalog with the contents of a Scryfall bulk file.
///
/// Accepts a JSON array of cards (the legacy `.json` bulk format) or JSON
/// Lines (one card per line, the current format), either optionally gzipped.
/// The format is detected from the content, not the file name.
///
/// After loading, computes `is_default`, the `new_*` flags and
/// `oracle_stats` over the whole catalog. The `sets` table is left alone.
///
/// Runs in a single transaction: on error the previous catalog is kept.
/// Also writes the `meta` rows `catalog.source_file`, `catalog.imported_at`
/// and `catalog.unknown_formats` (comma-separated, sorted; empty if none).
pub fn import_file(conn: &mut Connection, path: &Path) -> Result<ImportStats, Error> {
    import::import_file(conn, path)
}

/// Download Scryfall's set list (`GET /sets`) into `dest_dir` as
/// `sets-<YYYYMMDD>.json` (today, UTC), returning its path. If today's file
/// already exists it is reused without a request. Older `sets-*.json` files
/// are removed after a successful download.
pub fn download_sets(dest_dir: &Path) -> Result<PathBuf, Error> {
    sets::download_sets(dest_dir)
}

/// The newest `sets-*.json` in `dir`, if any (e.g. next to the database).
pub fn newest_sets_file(dir: &Path) -> Option<PathBuf> {
    sets::newest_sets_file(dir)
}

/// Replace the `sets` table with the sets in a Scryfall set list JSON file
/// (the `/sets` response), returning how many were stored. Codes are stored
/// lowercase. The cards are left alone. Also writes the `meta` row
/// `catalog.sets_source_file` and `catalog.sets_imported_at`.
pub fn import_sets(conn: &mut Connection, path: &Path) -> Result<usize, Error> {
    sets::import_sets(conn, path)
}
