//! SQLite connection setup and schema migrations.

use std::path::Path;

use rusqlite::Connection;

/// Bump when adding a migration to [`MIGRATIONS`].
const MIGRATIONS: &[&str] = &[SCHEMA_V1];

/// Card catalog schema. One row in `cards` per Scryfall printing
/// (from the `default_cards` bulk file). The catalog is rebuilt from Scryfall
/// on every import, so it holds no user data.
///
/// Conventions (the importer writes them, search relies on them):
/// - Colors are bitmasks, see [`crate::model::color`]. For multi-faced cards,
///   `cards.colors` is the union of the faces' colors. When Scryfall omits a
///   face's colors (split, adventure, flip, prepare), they are derived from
///   the face's mana cost; a face with no cost gets the card's colors.
/// - For multi-faced cards, top-level `mana_cost` joins the faces' non-empty
///   costs with `" // "`, `oracle_text` joins non-empty face texts with
///   `"\n//\n"`, and `type_line` uses Scryfall's combined value. Missing
///   top-level `cmc`, `power`, `toughness`, `loyalty`, `defense` and
///   `oracle_id` fall back to the first face. Per-face data is in `card_faces`.
/// - `name_folded` columns hold [`crate::model::text::fold`] of the name, for
///   accent- and case-insensitive name search.
/// - `set_code` is lowercase.
/// - `keywords` is a JSON array of strings.
/// - Legalities are three bitmasks over [`crate::model::format::ALL`]:
///   `legal_formats` (status `legal`), `banned_formats`, `restricted_formats`.
///   A format in none of them is `not_legal`. Unknown formats are dropped.
/// - Image URLs live in `card_images` (front face) and `card_faces`, keeping
///   `cards` rows small so full scans during search stay cheap.
const SCHEMA_V1: &str = r#"
CREATE TABLE meta (
    key   TEXT PRIMARY KEY,
    value TEXT NOT NULL
) WITHOUT ROWID;

CREATE TABLE cards (
    id                 TEXT PRIMARY KEY,
    oracle_id          TEXT,
    name               TEXT NOT NULL,
    name_folded        TEXT NOT NULL,
    lang               TEXT NOT NULL,
    layout             TEXT NOT NULL,
    mana_cost          TEXT,
    cmc                REAL NOT NULL DEFAULT 0,
    type_line          TEXT,
    oracle_text        TEXT,
    power              TEXT,
    toughness          TEXT,
    loyalty            TEXT,
    defense            TEXT,
    colors             INTEGER NOT NULL DEFAULT 0,
    color_identity     INTEGER NOT NULL DEFAULT 0,
    keywords           TEXT NOT NULL DEFAULT '[]',
    legal_formats      INTEGER NOT NULL DEFAULT 0,
    banned_formats     INTEGER NOT NULL DEFAULT 0,
    restricted_formats INTEGER NOT NULL DEFAULT 0,
    set_code           TEXT NOT NULL,
    set_name           TEXT NOT NULL,
    collector_number   TEXT NOT NULL,
    rarity             TEXT NOT NULL,
    released_at        TEXT NOT NULL,
    artist             TEXT,
    digital            INTEGER NOT NULL DEFAULT 0,
    usd                REAL,
    usd_foil           REAL,
    eur                REAL,
    tix                REAL,
    edhrec_rank        INTEGER
);

CREATE INDEX cards_oracle_id   ON cards (oracle_id);
CREATE INDEX cards_name_folded ON cards (name_folded);
CREATE INDEX cards_set         ON cards (set_code, collector_number);
CREATE INDEX cards_released_at ON cards (released_at);

CREATE TABLE card_images (
    card_id  TEXT PRIMARY KEY REFERENCES cards (id) ON DELETE CASCADE,
    small    TEXT,
    normal   TEXT,
    large    TEXT,
    art_crop TEXT
);

CREATE TABLE card_faces (
    card_id        TEXT NOT NULL REFERENCES cards (id) ON DELETE CASCADE,
    face_index     INTEGER NOT NULL,
    name           TEXT NOT NULL,
    name_folded    TEXT NOT NULL,
    mana_cost      TEXT,
    type_line      TEXT,
    oracle_text    TEXT,
    power          TEXT,
    toughness      TEXT,
    loyalty        TEXT,
    defense        TEXT,
    colors         INTEGER NOT NULL DEFAULT 0,
    image_normal   TEXT,
    image_large    TEXT,
    image_art_crop TEXT,
    PRIMARY KEY (card_id, face_index)
) WITHOUT ROWID;
"#;

/// Open (creating if needed) the database at `path` and run migrations.
pub fn open(path: impl AsRef<Path>) -> rusqlite::Result<Connection> {
    let conn = Connection::open(path)?;
    // WAL + NORMAL is durable enough for a local cache and much faster.
    // A larger page cache, in-memory temp tables (search sorts/groups) and
    // memory-mapped reads keep searches fast on a long-lived connection.
    conn.execute_batch(
        "PRAGMA journal_mode = WAL;
         PRAGMA synchronous = NORMAL;
         PRAGMA cache_size = -65536;
         PRAGMA mmap_size = 268435456;
         PRAGMA temp_store = MEMORY;",
    )?;
    setup(conn)
}

/// In-memory database with the full schema, for tests.
pub fn open_in_memory() -> rusqlite::Result<Connection> {
    setup(Connection::open_in_memory()?)
}

fn setup(mut conn: Connection) -> rusqlite::Result<Connection> {
    conn.execute_batch("PRAGMA foreign_keys = ON;")?;
    migrate(&mut conn)?;
    Ok(conn)
}

fn migrate(conn: &mut Connection) -> rusqlite::Result<()> {
    let current: usize = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    for (i, sql) in MIGRATIONS.iter().enumerate().skip(current) {
        let tx = conn.transaction()?;
        tx.execute_batch(sql)?;
        tx.pragma_update(None, "user_version", i + 1)?;
        tx.commit()?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn migrates_fresh_db() {
        let conn = open_in_memory().unwrap();
        let v: usize = conn.query_row("PRAGMA user_version", [], |r| r.get(0)).unwrap();
        assert_eq!(v, MIGRATIONS.len());
    }
}
