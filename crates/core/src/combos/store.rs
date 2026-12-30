//! What's kept of Commander Spellbook's file, in a database of its own: it can
//! be downloaded again, so it can be deleted at any time and isn't synced.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io::{Read as _, Write as _};
use std::path::Path;
use std::time::Duration;

use flate2::Compression;
use flate2::read::DeflateDecoder;
use flate2::write::DeflateEncoder;
use rusqlite::{Connection, OptionalExtension as _, Transaction, TransactionBehavior, params};

use super::Error;
use super::read::{self, Download, Variant};
use crate::ids;
use crate::model::{color, format};

const VERSION: i64 = 2;

const DROP: &str = "
DROP TABLE IF EXISTS meta; DROP TABLE IF EXISTS cards; DROP TABLE IF EXISTS pieces;
DROP TABLE IF EXISTS kinds; DROP TABLE IF EXISTS needs; DROP TABLE IF EXISTS combos;
";

const SCHEMA: &str = "
CREATE TABLE meta (key TEXT PRIMARY KEY, value) WITHOUT ROWID;
CREATE TABLE cards (id INTEGER PRIMARY KEY, oracle_id TEXT NOT NULL UNIQUE);
-- The cards of the combos.
CREATE TABLE pieces (
    card      INTEGER NOT NULL,
    combo     INTEGER NOT NULL,
    quantity  INTEGER NOT NULL,
    -- Only as the commander.
    commander INTEGER NOT NULL,
    PRIMARY KEY (card, combo)
) WITHOUT ROWID;
CREATE INDEX pieces_by_combo ON pieces (combo);
-- Kinds of cards, by Commander Spellbook's id. The query is Scryfall's.
CREATE TABLE kinds (id INTEGER PRIMARY KEY, name TEXT NOT NULL, query TEXT);
-- The kinds of cards the combos need besides.
CREATE TABLE needs (
    combo     INTEGER NOT NULL,
    kind      INTEGER NOT NULL,
    quantity  INTEGER NOT NULL,
    commander INTEGER NOT NULL,
    PRIMARY KEY (combo, kind, commander)
) WITHOUT ROWID;
CREATE TABLE combos (
    id         INTEGER PRIMARY KEY,
    -- Rows in `pieces`.
    pieces     INTEGER NOT NULL,
    -- As `model::color` has them.
    identity   INTEGER NOT NULL,
    -- As `model::format` has them.
    formats    INTEGER NOT NULL,
    popularity INTEGER NOT NULL,
    -- Commander Spellbook's id, and what there's to read: see `Text`.
    text       BLOB NOT NULL
);
";

/// Between the parts of a [`Text`]: a character made for that.
const SEPARATOR: &str = "\u{1f}";
/// How often [`super::update`] says how far it is.
const PROGRESS: u32 = 1000;

/// What's in the store.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Info {
    pub combos: u32,
    /// The date Commander Spellbook made the file, `YYYY-MM-DD`.
    pub made: Option<String>,
    /// When it was last asked for a newer one, in Unix milliseconds.
    pub checked_at: i64,
}

/// A combo most of the cards of which are in a deck.
pub(super) struct Row {
    pub id: i64,
    pub identity: u8,
    pub formats: u32,
    pub popularity: u32,
    /// Those that are, by Oracle id, with how many copies of the deck's it
    /// takes.
    pub cards: Vec<(String, u32)>,
    /// The one that isn't, or not in enough copies: there's one too few.
    pub missing: Option<String>,
}

pub(super) struct Kind {
    pub name: String,
    pub query: Option<String>,
}

pub(super) struct Need {
    pub kind: i64,
    pub quantity: u32,
    pub commander: bool,
}

#[derive(Debug, Default, PartialEq)]
pub(super) struct Text {
    pub key: String,
    pub mana: String,
    pub results: Vec<String>,
    pub prerequisites: Vec<String>,
    pub steps: Vec<String>,
}

#[derive(Debug)]
pub struct Store {
    conn: Connection,
}

impl Store {
    /// What the file is called, next to the user's.
    pub const FILE: &str = "spellbook.sqlite";

    /// Open the store, making it if it isn't there.
    pub fn open(path: &Path) -> rusqlite::Result<Store> {
        let mut conn = Connection::open(path)?;
        conn.busy_timeout(Duration::from_secs(5))?;
        // Combos can be looked for while newer ones are written.
        conn.execute_batch("PRAGMA journal_mode = WAL; PRAGMA synchronous = NORMAL;")?;
        let version = |c: &Connection| -> rusqlite::Result<i64> {
            c.query_row("PRAGMA user_version", [], |r| r.get(0))
        };
        if version(&conn)? != VERSION {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            // Unless another program just did.
            if version(&tx)? != VERSION {
                tx.execute_batch(DROP)?;
                tx.execute_batch(SCHEMA)?;
                tx.pragma_update(None, "user_version", VERSION)?;
            }
            tx.commit()?;
        }
        Ok(Store { conn })
    }

    /// Until it's dropped, everything read is from one version of the file,
    /// even if [`super::update`] replaces it meanwhile: ids are only good for
    /// the version they're from.
    pub(super) fn snapshot(&self) -> rusqlite::Result<Transaction<'_>> {
        self.conn.unchecked_transaction()
    }

    /// `None` until something was downloaded.
    pub fn info(&self) -> rusqlite::Result<Option<Info>> {
        let Some(combos) = self.meta("combos")? else {
            return Ok(None);
        };
        Ok(Some(Info {
            combos,
            made: self.meta("made")?,
            checked_at: self.meta("checked_at")?.unwrap_or(0),
        }))
    }

    fn meta<T: rusqlite::types::FromSql>(&self, key: &str) -> rusqlite::Result<Option<T>> {
        self.conn
            .prepare_cached("SELECT value FROM meta WHERE key = ?1 AND value IS NOT NULL")?
            .query_row([key], |r| r.get(0))
            .optional()
    }

    pub(super) fn etag(&self) -> rusqlite::Result<Option<String>> {
        self.meta("etag")
    }

    /// The formats Commander Spellbook says something about.
    pub(super) fn formats(&self) -> rusqlite::Result<u32> {
        Ok(self.meta("formats")?.unwrap_or(0))
    }

    /// There's nothing newer now.
    pub(super) fn checked(&self) -> rusqlite::Result<()> {
        set_meta(&self.conn, "checked_at", ids::now_ms())
    }

    /// Replace everything with what's in the file.
    pub(super) fn fill(
        &mut self,
        download: Download,
        progress: &mut dyn FnMut(u32),
    ) -> Result<(), Error> {
        let tx = (self.conn).transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute_batch(DROP)?;
        tx.execute_batch(SCHEMA)?;
        let mut writer = Writer {
            conn: &tx,
            cards: HashMap::new(),
            kinds: BTreeSet::new(),
            formats: 0,
            combos: 0,
        };
        let made = read::variants(download.body, &mut |variant| {
            writer.put(&variant)?;
            if writer.combos.is_multiple_of(PROGRESS) {
                progress(writer.combos);
            }
            Ok(())
        })?;
        if writer.combos == 0 {
            return Err(Error::Empty);
        }
        set_meta(&tx, "combos", writer.combos)?;
        set_meta(&tx, "formats", writer.formats)?;
        set_meta(&tx, "etag", download.etag)?;
        let date = made.as_deref().and_then(|m| m.get(..10));
        set_meta(&tx, "made", date)?;
        set_meta(&tx, "checked_at", ids::now_ms())?;
        tx.commit()?;
        // It all went through the log, which would stay that large. If someone
        // is reading, it's for another time.
        let _ = (self.conn).query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()));
        Ok(())
    }

    /// The combos of which a deck has every card, or all but one copy of one,
    /// going by Oracle ids. Not those that need another commander than the
    /// deck's. With those that need a single card, besides some of a kind, even
    /// if the deck has nothing of them.
    pub(super) fn candidates(
        &self,
        copies: &HashMap<&str, u32>,
        commanders: &BTreeSet<&str>,
    ) -> rusqlite::Result<Vec<Row>> {
        // The deck's cards by their id here.
        let mut cards: HashMap<i64, &str> = HashMap::new();
        let mut stmt = (self.conn).prepare_cached("SELECT id FROM cards WHERE oracle_id = ?1")?;
        for oracle_id in copies.keys() {
            if let Some(id) = stmt.query_row([oracle_id], |r| r.get(0)).optional()? {
                cards.insert(id, oracle_id);
            }
        }

        // No card of the deck leads to one that lacks its only card.
        let mut has: BTreeMap<i64, Vec<(i64, u32)>> = (self.conn)
            .prepare_cached(
                "SELECT DISTINCT n.combo FROM needs n JOIN combos c ON c.id = n.combo
                 WHERE c.pieces = 1",
            )?
            .query_map([], |r| Ok((r.get(0)?, Vec::new())))?
            .collect::<rusqlite::Result<_>>()?;
        let mut stmt = (self.conn)
            .prepare_cached("SELECT combo, quantity, commander FROM pieces WHERE card = ?1")?;
        for (&card, oracle_id) in &cards {
            let mut rows = stmt.query([card])?;
            while let Some(r) = rows.next()? {
                let (quantity, commander): (u32, bool) = (r.get(1)?, r.get(2)?);
                let has = has.entry(r.get(0)?).or_default();
                if copies[oracle_id] >= quantity && (!commander || commanders.contains(oracle_id)) {
                    has.push((card, quantity));
                }
            }
        }

        let mut combo = self.conn.prepare_cached(
            "SELECT pieces, identity, formats, popularity FROM combos WHERE id = ?1",
        )?;
        let mut found = Vec::new();
        for (id, mut has) in has {
            let mut rows = combo.query([id])?;
            let Some(r) = rows.next()? else { continue };
            let pieces: usize = r.get(0)?;
            if has.len() + 1 < pieces {
                continue;
            }
            let missing = match has.len() < pieces {
                true => match self.missing(id, &has, &cards, copies)? {
                    Some((card, oracle_id, copies)) => {
                        if copies > 0 {
                            has.push((card, copies));
                        }
                        Some(oracle_id)
                    }
                    None => continue,
                },
                false => None,
            };
            has.sort_unstable();
            found.push(Row {
                id,
                identity: r.get(1)?,
                formats: r.get(2)?,
                popularity: r.get(3)?,
                cards: has
                    .iter()
                    .map(|(c, n)| (cards[c].to_string(), *n))
                    .collect(),
                missing,
            });
        }
        Ok(found)
    }

    /// The combos of two cards and nothing else of which a deck has both, the
    /// most popular first, going by Oracle ids.
    pub(super) fn pairs(
        &self,
        copies: &HashMap<&str, u32>,
        commanders: &BTreeSet<&str>,
    ) -> rusqlite::Result<Vec<Row>> {
        let json = |ids: Vec<&str>| serde_json::Value::from(ids).to_string();
        self.conn
            .prepare_cached(
                "SELECT c.id, c.identity, c.formats, c.popularity,
                        min(k.oracle_id), max(k.oracle_id)
                 FROM json_each(?1) deck
                 JOIN cards k ON k.oracle_id = deck.value
                 JOIN pieces p ON p.card = k.id
                 JOIN combos c ON c.id = p.combo
                 WHERE c.pieces = 2 AND p.quantity = 1
                   AND (NOT p.commander OR k.oracle_id IN (SELECT value FROM json_each(?2)))
                   AND NOT EXISTS (SELECT 1 FROM needs n WHERE n.combo = c.id)
                 GROUP BY c.id HAVING count(*) = 2
                 ORDER BY c.popularity DESC, c.id",
            )?
            .query_map(
                [
                    json(copies.keys().copied().collect()),
                    json(commanders.iter().copied().collect()),
                ],
                |r| {
                    Ok(Row {
                        id: r.get(0)?,
                        identity: r.get(1)?,
                        formats: r.get(2)?,
                        popularity: r.get(3)?,
                        cards: vec![(r.get(4)?, 1), (r.get(5)?, 1)],
                        missing: None,
                    })
                },
            )?
            .collect()
    }

    /// The one card of a combo that isn't among `has`, with its Oracle id and
    /// the copies there are in the deck. `None` if adding one isn't what it
    /// takes: it needs more, or has to be the commander.
    fn missing(
        &self,
        combo: i64,
        has: &[(i64, u32)],
        deck: &HashMap<i64, &str>,
        copies: &HashMap<&str, u32>,
    ) -> rusqlite::Result<Option<(i64, String, u32)>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT p.card, p.quantity, p.commander, c.oracle_id
             FROM pieces p JOIN cards c ON c.id = p.card WHERE p.combo = ?1",
        )?;
        let mut rows = stmt.query([combo])?;
        while let Some(r) = rows.next()? {
            let card: i64 = r.get(0)?;
            if has.iter().any(|(c, _)| *c == card) {
                continue;
            }
            let (quantity, commander): (u32, bool) = (r.get(1)?, r.get(2)?);
            let there = deck.get(&card).map_or(0, |oracle_id| copies[oracle_id]);
            return match commander || there + 1 < quantity {
                true => Ok(None),
                false => Ok(Some((card, r.get(3)?, there))),
            };
        }
        Ok(None)
    }

    pub(super) fn kinds(&self) -> rusqlite::Result<HashMap<i64, Kind>> {
        self.conn
            .prepare_cached("SELECT id, name, query FROM kinds")?
            .query_map([], |r| {
                let kind = Kind {
                    name: r.get(1)?,
                    query: r.get(2)?,
                };
                Ok((r.get(0)?, kind))
            })?
            .collect()
    }

    pub(super) fn needs(&self, combo: i64) -> rusqlite::Result<Vec<Need>> {
        self.conn
            .prepare_cached("SELECT kind, quantity, commander FROM needs WHERE combo = ?1")?
            .query_map([combo], |r| {
                Ok(Need {
                    kind: r.get(0)?,
                    quantity: r.get(1)?,
                    commander: r.get(2)?,
                })
            })?
            .collect()
    }

    pub(super) fn text(&self, combo: i64) -> Result<Text, Error> {
        let blob: Vec<u8> = self
            .conn
            .prepare_cached("SELECT text FROM combos WHERE id = ?1")?
            .query_row([combo], |r| r.get(0))?;
        Ok(Text::unpack(&blob)?)
    }

    #[cfg(test)]
    pub(super) fn connection(&self) -> &Connection {
        &self.conn
    }
}

fn set_meta(conn: &Connection, key: &str, value: impl rusqlite::ToSql) -> rusqlite::Result<()> {
    conn.prepare_cached("INSERT OR REPLACE INTO meta (key, value) VALUES (?1, ?2)")?
        .execute(params![key, value])?;
    Ok(())
}

struct Writer<'a> {
    conn: &'a Connection,
    /// The ids they got, by Oracle id.
    cards: HashMap<String, i64>,
    kinds: BTreeSet<i64>,
    formats: u32,
    combos: u32,
}

impl Writer<'_> {
    fn put(&mut self, variant: &Variant) -> Result<(), Error> {
        // Several lines can be about one card.
        let mut pieces: BTreeMap<&str, (u32, bool)> = BTreeMap::new();
        for used in &variant.uses {
            // Without knowing all its cards there's no telling who has it.
            let Some(oracle_id) = used.card.oracle_id.as_deref() else {
                return Ok(());
            };
            let piece = pieces.entry(oracle_id).or_default();
            piece.0 += used.quantity;
            piece.1 |= used.must_be_commander;
        }
        if pieces.is_empty() {
            return Ok(());
        }
        let id = i64::from(self.combos) + 1;
        for (oracle_id, (quantity, commander)) in &pieces {
            let card = self.card(oracle_id)?;
            self.conn
                .prepare_cached(
                    "INSERT INTO pieces (card, combo, quantity, commander) VALUES (?1, ?2, ?3, ?4)",
                )?
                .execute(params![card, id, quantity, commander])?;
        }
        for need in &variant.requires {
            let kind = &need.template;
            if self.kinds.insert(kind.id) {
                let query = (kind.scryfall_query.as_deref()).filter(|q| !q.trim().is_empty());
                self.conn.execute(
                    "INSERT INTO kinds (id, name, query) VALUES (?1, ?2, ?3)",
                    params![kind.id, kind.name, query],
                )?;
            }
            self.conn
                .prepare_cached(
                    "INSERT INTO needs (combo, kind, quantity, commander) VALUES (?1, ?2, ?3, ?4)
                     ON CONFLICT DO UPDATE SET quantity = quantity + excluded.quantity",
                )?
                .execute(params![id, kind.id, need.quantity, need.must_be_commander])?;
        }
        let mut formats = 0;
        for (name, legal) in &variant.legalities {
            let bit = format::bit(name).unwrap_or(0);
            self.formats |= bit;
            if *legal {
                formats |= bit;
            }
        }
        self.conn
            .prepare_cached(
                "INSERT INTO combos (id, pieces, identity, formats, popularity, text)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            )?
            .execute(params![
                id,
                pieces.len(),
                identity(&variant.identity),
                formats,
                variant.popularity.unwrap_or(0),
                Text::new(variant).pack()?
            ])?;
        self.combos += 1;
        Ok(())
    }

    fn card(&mut self, oracle_id: &str) -> rusqlite::Result<i64> {
        if let Some(&id) = self.cards.get(oracle_id) {
            return Ok(id);
        }
        let id = self.cards.len() as i64 + 1;
        self.conn
            .prepare_cached("INSERT INTO cards (id, oracle_id) VALUES (?1, ?2)")?
            .execute(params![id, oracle_id])?;
        self.cards.insert(oracle_id.to_string(), id);
        Ok(id)
    }
}

/// `BGU`, or `C` for none.
fn identity(letters: &str) -> u8 {
    (letters.chars()).fold(0, |mask, letter| {
        mask | match letter {
            'W' => color::W,
            'U' => color::U,
            'B' => color::B,
            'R' => color::R,
            'G' => color::G,
            _ => 0,
        }
    })
}

/// The lines with something on them.
fn lines(text: &str) -> impl Iterator<Item = String> {
    (text.lines().map(str::trim))
        .filter(|line| !line.is_empty())
        .map(str::to_string)
}

impl Text {
    fn new(variant: &Variant) -> Text {
        let results = |statuses: &[&str]| -> Vec<String> {
            (variant.produces.iter())
                .filter(|p| {
                    let status = p.feature.status.as_deref().unwrap_or("S");
                    statuses.is_empty() || statuses.contains(&status)
                })
                .map(|p| p.feature.name.clone())
                .collect()
        };
        // What it's for before what else comes of it.
        let mut shown = results(&["S"]);
        shown.extend(results(&["C"]));
        if shown.is_empty() {
            shown = results(&[]);
        }
        let text = |text: &Option<String>| text.clone().unwrap_or_default();
        Text {
            key: variant.id.clone(),
            mana: text(&variant.mana_needed).trim().to_string(),
            results: shown,
            prerequisites: lines(&text(&variant.easy_prerequisites))
                .chain(lines(&text(&variant.notable_prerequisites)))
                .collect(),
            steps: lines(&text(&variant.description)).collect(),
        }
    }

    /// Its parts, with the lists a line for each item. Compressed: there's a
    /// lot of it, and only a little is read at a time.
    fn pack(&self) -> std::io::Result<Vec<u8>> {
        let lists = [&self.results, &self.prerequisites, &self.steps].map(|l| l.join("\n"));
        let text = [&self.key, &self.mana]
            .into_iter()
            .chain(&lists)
            .map(String::as_str)
            .collect::<Vec<_>>()
            .join(SEPARATOR);
        let mut out = DeflateEncoder::new(Vec::new(), Compression::default());
        out.write_all(text.as_bytes())?;
        out.finish()
    }

    fn unpack(blob: &[u8]) -> std::io::Result<Text> {
        let mut text = String::new();
        DeflateDecoder::new(blob).read_to_string(&mut text)?;
        let mut parts = text.split(SEPARATOR);
        let mut part = || parts.next().unwrap_or_default();
        Ok(Text {
            key: part().to_string(),
            mana: part().to_string(),
            results: lines(part()).collect(),
            prerequisites: lines(part()).collect(),
            steps: lines(part()).collect(),
        })
    }
}
