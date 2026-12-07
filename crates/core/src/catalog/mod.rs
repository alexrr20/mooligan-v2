//! Scryfall bulk data: download and import into the local catalog.
//!
//! - [`download`] fetches the bulk-data index from the Scryfall API and streams
//!   the chosen bulk file to disk.
//! - [`import_file`] streams a bulk JSON file (hundreds of MB for
//!   `default_cards`) into SQLite without ever holding the whole file in memory.

use std::path::{Path, PathBuf};

use rusqlite::Connection;

mod download;
mod import;
mod scryfall;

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
}

/// Which Scryfall bulk file to use.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BulkKind {
    /// Every printing in English (or the only language it was printed in).
    DefaultCards,
    /// One printing per Oracle card. Much smaller; handy for testing.
    OracleCards,
}

impl BulkKind {
    /// The `type` of this bulk file in Scryfall's bulk-data index.
    pub fn scryfall_type(self) -> &'static str {
        match self {
            BulkKind::DefaultCards => "default_cards",
            BulkKind::OracleCards => "oracle_cards",
        }
    }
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

/// Download the latest bulk file of `kind` into `dest_dir`, returning its path.
///
/// Scryfall now serves bulk data as gzipped JSON Lines; that file is stored
/// as-is (`<type>-<updated_at>.jsonl.gz`). If the index only offers the legacy
/// JSON array it is stored as `<type>-<updated_at>.json`. If the file already
/// exists the download is skipped. Older files of the same kind in `dest_dir` are removed
/// after a successful download.
pub fn download(kind: BulkKind, dest_dir: &Path) -> Result<PathBuf, Error> {
    download::download(kind, dest_dir)
}

/// Replace the catalog with the contents of a Scryfall bulk file.
///
/// Accepts a JSON array of cards (the legacy `.json` bulk format) or JSON
/// Lines (one card per line, the current format), either optionally gzipped.
/// The format is detected from the content, not the file name.
///
/// Runs in a single transaction: on error the previous catalog is kept.
/// Also writes the `meta` rows `catalog.source_file`, `catalog.imported_at`
/// and `catalog.unknown_formats` (comma-separated, sorted; empty if none).
pub fn import_file(conn: &mut Connection, path: &Path) -> Result<ImportStats, Error> {
    import::import_file(conn, path)
}
