//! The decks found so far, in a database of their own: it's all on the site,
//! so it can be deleted at any time, and it isn't synced.

use std::collections::HashSet;
use std::path::Path;

use rusqlite::{Connection, OptionalExtension as _, params};

use super::Pool;
use crate::deck_sites::Listing;
use crate::ids;

const VERSION: i64 = 3;

const SCHEMA: &str = "
-- What lists said of decks, whether they were read or not.
CREATE TABLE listed (
    id       INTEGER PRIMARY KEY,
    name     TEXT NOT NULL,
    owner    TEXT NOT NULL,
    views    INTEGER NOT NULL,
    comments INTEGER NOT NULL,
    size     INTEGER NOT NULL,
    colors   INTEGER NOT NULL,
    -- One per line.
    tags     TEXT NOT NULL,
    at       INTEGER NOT NULL
);
-- The cards they came up for, by Oracle id.
CREATE TABLE hits (
    deck INTEGER NOT NULL REFERENCES listed (id) ON DELETE CASCADE,
    card TEXT NOT NULL,
    PRIMARY KEY (deck, card)
) WITHOUT ROWID;
-- The cards that were looked for.
CREATE TABLE searches (
    card TEXT PRIMARY KEY,
    at   INTEGER NOT NULL
);
CREATE TABLE decks (
    id       INTEGER PRIMARY KEY,
    name     TEXT NOT NULL,
    owner    TEXT NOT NULL,
    views    INTEGER NOT NULL,
    likes    INTEGER NOT NULL,
    comments INTEGER NOT NULL,
    -- For importing it.
    text     TEXT NOT NULL,
    read_at  INTEGER NOT NULL
);
-- Of the decks that can be used. The rest have none, and are there so as not
-- to be read again.
CREATE TABLE cards (
    deck      INTEGER NOT NULL REFERENCES decks (id) ON DELETE CASCADE,
    oracle_id TEXT NOT NULL,
    card_id   TEXT NOT NULL,
    quantity  INTEGER NOT NULL,
    commander INTEGER NOT NULL,
    basic     INTEGER NOT NULL,
    PRIMARY KEY (deck, oracle_id)
) WITHOUT ROWID;
-- The decks that were found for the user's cards: those of a group, by its id,
-- or the collection's, without one.
CREATE TABLE found (
    deck   INTEGER NOT NULL REFERENCES decks (id) ON DELETE CASCADE,
    source TEXT NOT NULL,
    PRIMARY KEY (deck, source)
) WITHOUT ROWID;
-- What those cards were at the last search, by Oracle id.
CREATE TABLE had (
    source TEXT NOT NULL,
    card   TEXT NOT NULL,
    PRIMARY KEY (source, card)
) WITHOUT ROWID;
CREATE TABLE waits (until INTEGER NOT NULL);
";

const DAY: i64 = 24 * 60 * 60 * 1000;
/// How long a deck is kept: after that it may have changed, or be gone.
const KEPT: i64 = 30 * DAY;
/// How long until a card can have enough new decks to look for it again.
const SEARCHED: i64 = 7 * DAY;
/// How long to leave the site alone once it says it's too much.
const WAIT: i64 = 5 * 60 * 1000;
/// How many cards can come and go before what was found for the others is no
/// longer shown: this part of them, and at least a few.
const CHANGED: f64 = 0.1;
const FEW: usize = 10;

/// A deck in the store.
#[derive(Debug)]
pub(super) struct Deck {
    pub id: i64,
    pub name: String,
    pub owner: String,
    pub views: i64,
    pub likes: i64,
    pub comments: i64,
    pub cards: Vec<Card>,
}

/// A deck in a list.
#[derive(Debug)]
pub(super) struct Listed {
    pub deck: Listing,
    /// Cards it came up for.
    pub hits: u32,
    /// Whether it was read since, whatever came of it.
    pub read: bool,
}

/// A card of a deck, in all of its boards but the sideboard and maybeboard.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Card {
    pub oracle_id: String,
    pub card_id: String,
    pub quantity: u32,
    pub commander: bool,
    pub basic: bool,
}

/// The decks read so far.
#[derive(Debug)]
pub struct Store {
    conn: Connection,
}

impl Store {
    /// What the file is called, next to the user's.
    pub const FILE: &str = "archidekt.sqlite";

    /// Open the store, making it if it isn't there.
    pub fn open(path: &Path) -> rusqlite::Result<Store> {
        let mut conn = Connection::open(path)?;
        // A search writes while the results are read.
        conn.execute_batch(
            "PRAGMA journal_mode = WAL; PRAGMA synchronous = NORMAL; PRAGMA foreign_keys = ON;",
        )?;
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let version: i64 = tx.query_row("PRAGMA user_version", [], |r| r.get(0))?;
        if version != VERSION {
            tx.execute_batch(
                "DROP TABLE IF EXISTS found; DROP TABLE IF EXISTS had;
                 DROP TABLE IF EXISTS cards; DROP TABLE IF EXISTS decks;
                 DROP TABLE IF EXISTS hits; DROP TABLE IF EXISTS listed;
                 DROP TABLE IF EXISTS searches; DROP TABLE IF EXISTS waits;",
            )?;
            tx.execute_batch(SCHEMA)?;
            tx.pragma_update(None, "user_version", VERSION)?;
        }
        let old = ids::now_ms() - KEPT;
        tx.execute("DELETE FROM decks WHERE read_at < ?1", [old])?;
        tx.execute("DELETE FROM listed WHERE at < ?1", [old])?;
        tx.commit()?;
        Ok(Store { conn })
    }

    /// Those that were found for these cards.
    pub(super) fn decks(&self, pool: &Pool) -> rusqlite::Result<Vec<Deck>> {
        self.read(
            "WHERE d.id IN (SELECT deck FROM found WHERE source = ?1)",
            [pool.source()],
        )
    }

    /// Count a deck that was read among those found for these cards. `false`
    /// if it was already, or can't be used.
    pub(super) fn find(&self, pool: &Pool, deck: i64) -> rusqlite::Result<bool> {
        let added = (self.conn)
            .prepare_cached(
                "INSERT OR IGNORE INTO found (deck, source)
                 SELECT id, ?2 FROM decks
                 WHERE id = ?1 AND EXISTS (SELECT 1 FROM cards WHERE deck = ?1)",
            )?
            .execute(params![deck, pool.source()])?;
        Ok(added > 0)
    }

    /// Whether the cards are too different from what they were at the last
    /// search for the decks it found to be about them.
    pub(super) fn outdated(&self, pool: &Pool) -> rusqlite::Result<bool> {
        let had: HashSet<String> = (self.conn)
            .prepare_cached("SELECT card FROM had WHERE source = ?1")?
            .query_map([pool.source()], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        if had.is_empty() {
            return Ok(false);
        }
        let same = had.iter().filter(|card| pool.has(card)).count();
        let all = had.len() + pool.copies.len() - same;
        let changed = all - same;
        Ok(changed > FEW && changed as f64 > CHANGED * all as f64)
    }

    /// There's a search with these cards now. If they were others at the last
    /// one, what it found for them is forgotten; the decks are still there,
    /// and don't have to be read again.
    pub(super) fn search_with(&self, pool: &Pool) -> rusqlite::Result<()> {
        let source = pool.source();
        let tx = self.conn.unchecked_transaction()?;
        if self.outdated(pool)? {
            tx.execute("DELETE FROM found WHERE source = ?1", [source])?;
        }
        tx.execute("DELETE FROM had WHERE source = ?1", [source])?;
        for card in pool.copies.keys() {
            tx.prepare_cached("INSERT INTO had (source, card) VALUES (?1, ?2)")?
                .execute([source, card.as_str()])?;
        }
        tx.commit()
    }

    pub(super) fn deck(&self, id: i64) -> rusqlite::Result<Option<Deck>> {
        Ok(self.read("WHERE d.id = ?1", [id])?.pop())
    }

    fn read(&self, which: &str, params: impl rusqlite::Params) -> rusqlite::Result<Vec<Deck>> {
        let mut stmt = self.conn.prepare_cached(&format!(
            "SELECT d.id, d.name, d.owner, d.views, d.likes, d.comments,
                    c.oracle_id, c.card_id, c.quantity, c.commander, c.basic
             FROM decks d JOIN cards c ON c.deck = d.id {which} ORDER BY d.id"
        ))?;
        let mut rows = stmt.query(params)?;
        let mut decks: Vec<Deck> = Vec::new();
        while let Some(r) = rows.next()? {
            let id = r.get(0)?;
            if decks.last().is_none_or(|d| d.id != id) {
                decks.push(Deck {
                    id,
                    name: r.get(1)?,
                    owner: r.get(2)?,
                    views: r.get(3)?,
                    likes: r.get(4)?,
                    comments: r.get(5)?,
                    cards: Vec::new(),
                });
            }
            if let Some(deck) = decks.last_mut() {
                deck.cards.push(Card {
                    oracle_id: r.get(6)?,
                    card_id: r.get(7)?,
                    quantity: r.get(8)?,
                    commander: r.get(9)?,
                    basic: r.get(10)?,
                });
            }
        }
        Ok(decks)
    }

    /// A deck as a card list to import.
    pub fn text(&self, id: i64) -> rusqlite::Result<Option<String>> {
        self.conn
            .prepare_cached("SELECT text FROM decks WHERE id = ?1")?
            .query_row([id], |r| r.get(0))
            .optional()
    }

    /// Keep what a list says of a deck, that came up for `card`.
    pub(super) fn list(&self, decks: &[Listing], card: Option<&str>) -> rusqlite::Result<()> {
        let tx = self.conn.unchecked_transaction()?;
        for deck in decks {
            tx.prepare_cached(
                "INSERT INTO listed (id, name, owner, views, comments, size, colors, tags, at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
                 ON CONFLICT (id) DO UPDATE SET
                    name = excluded.name, owner = excluded.owner, views = excluded.views,
                    comments = excluded.comments, size = excluded.size,
                    colors = excluded.colors, tags = excluded.tags, at = excluded.at",
            )?
            .execute(params![
                deck.id,
                deck.name,
                deck.owner,
                deck.views,
                deck.comments,
                deck.size,
                deck.colors,
                deck.tags.join("\n"),
                ids::now_ms()
            ])?;
            if let Some(card) = card {
                tx.prepare_cached("INSERT OR IGNORE INTO hits (deck, card) VALUES (?1, ?2)")?
                    .execute(params![deck.id, card])?;
            }
        }
        if let Some(card) = card {
            tx.execute(
                "INSERT OR REPLACE INTO searches (card, at) VALUES (?1, ?2)",
                params![card, ids::now_ms()],
            )?;
        }
        tx.commit()
    }

    /// What lists said, with how many of the cards that `count` each deck came
    /// up for.
    pub(super) fn listed(&self, count: impl Fn(&str) -> bool) -> rusqlite::Result<Vec<Listed>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT l.id, l.name, l.owner, l.views, l.comments, l.size, l.colors, l.tags, h.card,
                    EXISTS (SELECT 1 FROM decks d WHERE d.id = l.id)
             FROM listed l LEFT JOIN hits h ON h.deck = l.id ORDER BY l.id",
        )?;
        let mut rows = stmt.query([])?;
        let mut found: Vec<Listed> = Vec::new();
        while let Some(r) = rows.next()? {
            let id = r.get(0)?;
            if found.last().is_none_or(|l| l.deck.id != id) {
                let tags: String = r.get(7)?;
                let deck = Listing {
                    id,
                    name: r.get(1)?,
                    owner: r.get(2)?,
                    views: r.get(3)?,
                    comments: r.get(4)?,
                    size: r.get(5)?,
                    colors: r.get(6)?,
                    tags: tags.lines().map(str::to_string).collect(),
                };
                found.push(Listed {
                    deck,
                    hits: 0,
                    read: r.get(9)?,
                });
            }
            let card: Option<String> = r.get(8)?;
            if let Some(listed) = found.last_mut()
                && card.is_some_and(|card| count(&card))
            {
                listed.hits += 1;
            }
        }
        Ok(found)
    }

    /// Keep a deck. Without `cards` for one that can't be used.
    pub(super) fn put(
        &self,
        deck: &Listing,
        likes: i64,
        text: &str,
        cards: &[Card],
    ) -> rusqlite::Result<()> {
        let tx = self.conn.unchecked_transaction()?;
        // One that was there stays, with the cards it was found for.
        tx.execute(
            "INSERT INTO decks (id, name, owner, views, likes, comments, text, read_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
             ON CONFLICT (id) DO UPDATE SET
                name = excluded.name, owner = excluded.owner, views = excluded.views,
                likes = excluded.likes, comments = excluded.comments,
                text = excluded.text, read_at = excluded.read_at",
            params![
                deck.id,
                deck.name,
                deck.owner,
                deck.views,
                likes,
                deck.comments,
                text,
                ids::now_ms()
            ],
        )?;
        tx.execute("DELETE FROM cards WHERE deck = ?1", [deck.id])?;
        for card in cards {
            tx.prepare_cached(
                "INSERT INTO cards (deck, oracle_id, card_id, quantity, commander, basic)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            )?
            .execute(params![
                deck.id,
                card.oracle_id,
                card.card_id,
                card.quantity,
                card.commander,
                card.basic
            ])?;
        }
        tx.commit()
    }

    /// The cards that were looked for lately, by Oracle id.
    pub(super) fn searched(&self) -> rusqlite::Result<HashSet<String>> {
        self.conn
            .prepare_cached("SELECT card FROM searches WHERE at > ?1")?
            .query_map([ids::now_ms() - SEARCHED], |r| r.get(0))?
            .collect()
    }

    /// Leave the site alone for a while.
    pub(super) fn hold(&self) -> rusqlite::Result<()> {
        self.conn.execute("DELETE FROM waits", [])?;
        self.conn.execute(
            "INSERT INTO waits (until) VALUES (?1)",
            [ids::now_ms() + WAIT],
        )?;
        Ok(())
    }

    /// Minutes until the site can be asked again.
    pub(super) fn wait(&self) -> rusqlite::Result<Option<u32>> {
        let until: Option<i64> = self
            .conn
            .query_row("SELECT max(until) FROM waits", [], |r| r.get(0))?;
        // No longer than it should be, should the clock have been changed.
        let left = until.map_or(0, |until| until - ids::now_ms()).min(WAIT);
        Ok((left > 0).then(|| u32::try_from((left - 1) / 60_000 + 1).unwrap_or(1)))
    }

    #[cfg(test)]
    pub(super) fn connection(&self) -> &Connection {
        &self.conn
    }
}
