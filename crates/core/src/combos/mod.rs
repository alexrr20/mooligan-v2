//! Combos in a deck, and those it's one card short of, from [Commander
//! Spellbook](https://commanderspellbook.com).
//!
//! The site publishes all it knows as one file, for programs to read on their
//! own rather than ask it about every deck. [`update`] keeps what's needed of
//! it in a [`Store`], and [`find`] compares a deck with that: offline, and
//! without telling anyone what's in the deck.
//!
//! A combo needs cards, and sometimes any card of some kind (a *template*, such
//! as "Persist Creature"). Most kinds come with a Scryfall query, which is run
//! on the deck's cards. For those without one, or with one that can't be
//! searched for offline, all there's to do is to say so ([`Combo::check`]).
//!
//! They ask to be credited, with a link.

mod read;
mod store;
#[cfg(test)]
pub(crate) mod tests;

use std::cmp::Reverse;
use std::collections::{BTreeSet, HashMap};

use rusqlite::Connection;

pub use read::{CommanderSpellbook, Download, Source, open_file};
pub use store::{Info, Store};

use crate::cards::{SUMMARY_COLUMNS, summary_row};
use crate::decks::{DeckCard, DeckList};
use crate::model::{Board, CardSummary, format};
use crate::{collection, search};

/// The site, to link to.
pub const SITE_URL: &str = "https://commanderspellbook.com";

/// Cards listed in [`Found::near`]: a deck can be one card away from
/// thousands of combos.
const MAX_NEAR: usize = 100;
/// Combos listed for each of them.
const MAX_WITH: usize = 5;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("database error: {0}")]
    Db(#[from] rusqlite::Error),
    #[error("Commander Spellbook is getting too many requests; try again in a few minutes")]
    Busy,
    #[error("can't reach Commander Spellbook: {0}")]
    Http(#[source] Box<ureq::Error>),
    #[error("the download from Commander Spellbook broke off: {0}")]
    Io(#[from] std::io::Error),
    #[error("can't read Commander Spellbook's combos: {0}")]
    Json(#[source] serde_json::Error),
    #[error("Commander Spellbook's file has no combos")]
    Empty,
}

impl From<serde_json::Error> for Error {
    fn from(e: serde_json::Error) -> Self {
        match e.is_io() {
            true => Error::Io(e.into()),
            false => Error::Json(e),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Combo {
    /// Commander Spellbook's.
    pub id: String,
    /// Those of its cards that are in the deck, in the deck's printings.
    pub cards: Vec<CardSummary>,
    /// Kinds of card it needs too, which the deck has.
    pub kinds: Vec<String>,
    /// Kinds of card it needs too, without a way to tell whether the deck has
    /// any.
    pub check: Vec<String>,
    /// What it does, such as "Infinite mana".
    pub results: Vec<String>,
    /// To start it, such as `{2}{U}`. May be empty, or have words.
    pub mana: String,
    /// What has to be so before it starts, a line each.
    pub prerequisites: Vec<String>,
    /// How it goes, a line each.
    pub steps: Vec<String>,
    /// Decks with it, as Commander Spellbook counts them.
    pub popularity: u32,
}

impl Combo {
    /// Its page.
    pub fn url(&self) -> String {
        format!("{SITE_URL}/combo/{}/", self.id)
    }

    /// Whether it denies others their lands.
    pub fn denies_lands(&self) -> bool {
        self.results.iter().any(|result| is_land_denial(result))
    }
}

/// What a deck lacks for some combos.
#[derive(Debug, Clone, PartialEq)]
pub enum Lack {
    Card {
        card: Box<CardSummary>,
        /// Copies in the collection, of any printing.
        owned: u32,
    },
    /// Any card of a kind.
    Kind(String),
}

impl Lack {
    pub fn name(&self) -> &str {
        match self {
            Lack::Card { card, .. } => &card.name,
            Lack::Kind(name) => name,
        }
    }
}

/// Combos a deck would have with one more card.
#[derive(Debug, Clone, PartialEq)]
pub struct Near {
    pub lack: Lack,
    /// The most popular ones.
    pub combos: Vec<Combo>,
    /// How many there are.
    pub total: u32,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Found {
    /// In the deck, the most popular first.
    pub included: Vec<Combo>,
    /// The cards for the most popular combos first, only so many of them. No
    /// combos the deck's format or its commander's colors rule out.
    pub near: Vec<Near>,
}

/// Get what Commander Spellbook knows now, unless the store has it already.
/// `progress` is told how many combos were read so far, every now and then.
/// Returns whether there was something new. Blocks.
///
/// What was there before stays as it is until it's all read, and if that
/// fails.
pub fn update(
    store: &mut Store,
    source: &(impl Source + ?Sized),
    mut progress: impl FnMut(u32),
) -> Result<bool, Error> {
    match source.get(store.etag()?.as_deref())? {
        Some(download) => {
            store.fill(download, &mut progress)?;
            Ok(true)
        }
        None => {
            store.checked()?;
            Ok(false)
        }
    }
}

/// A combo that may be in the deck, or almost.
struct Candidate {
    row: store::Row,
    kinds: Vec<String>,
    check: Vec<String>,
}

impl Candidate {
    fn describe(self, store: &Store, deck: &Cards) -> Result<Combo, Error> {
        let text = store.text(self.row.id)?;
        Ok(Combo {
            id: text.key,
            cards: (self.row.cards.iter())
                .filter_map(|(id, _)| deck.shown.get(id.as_str()).map(|c| (*c).clone()))
                .collect(),
            kinds: self.kinds,
            check: self.check,
            results: text.results,
            mana: text.mana,
            prerequisites: text.prerequisites,
            steps: text.steps,
            popularity: self.row.popularity,
        })
    }
}

#[derive(PartialEq, Eq, Hash)]
enum Missing {
    /// By Oracle id.
    Card(String),
    Kind(String),
}

/// The combos in a deck's main deck, commanders and companion. `conn` is a
/// connection to the user's database.
pub fn find(conn: &Connection, store: &Store, list: &DeckList) -> Result<Found, Error> {
    let deck = Cards::new(list);
    let _snapshot = store.snapshot()?;
    let kinds = store.kinds()?;
    let format = (list.deck.format.as_deref()).map_or(0, |f| format::bit(f).unwrap_or(0));
    // Commander Spellbook doesn't know every format.
    let format = format & store.formats()?;

    let mut included: Vec<Candidate> = Vec::new();
    let mut near: HashMap<Missing, Vec<Candidate>> = HashMap::new();
    let mut has_kind = Kinds::new(conn, &deck);
    for row in store.candidates(&deck.copies, &deck.commanders)? {
        let mut candidate = Candidate {
            row,
            kinds: Vec::new(),
            check: Vec::new(),
        };
        let mut missing = candidate.row.missing.take().map(Missing::Card);
        let mut lacks = u32::from(missing.is_some());
        for need in store.needs(candidate.row.id)? {
            let kind = &kinds[&need.kind];
            let query = kind.query.as_deref();
            let name = kind.name.clone();
            match has_kind.short(need.kind, query, &need, &candidate.row.cards)? {
                Some(0) => candidate.kinds.push(name),
                None => candidate.check.push(name),
                Some(short) => {
                    lacks += short;
                    missing = Some(Missing::Kind(name));
                }
            }
        }
        match missing {
            None => included.push(candidate),
            Some(missing) => {
                let fits = candidate.row.identity & !deck.identity == 0
                    && candidate.row.formats & format == format;
                // Or any deck would be one card away from some.
                let begun = !candidate.row.cards.is_empty() || !candidate.kinds.is_empty();
                if lacks == 1 && fits && begun {
                    near.entry(missing).or_default().push(candidate);
                }
            }
        }
    }

    let popular = |c: &Candidate| (Reverse(c.row.popularity), c.row.id);
    included.sort_by_key(popular);
    let mut near: Vec<(Missing, Vec<Candidate>)> = near.into_iter().collect();
    for (_, combos) in &mut near {
        combos.sort_by_key(popular);
    }
    near.sort_by_key(|(_, combos)| popular(&combos[0]));

    let combo = |c: Candidate| c.describe(store, &deck);
    let mut found = Found {
        included: included.into_iter().map(combo).collect::<Result<_, _>>()?,
        near: Vec::new(),
    };
    for (missing, combos) in near {
        if found.near.len() == MAX_NEAR {
            break;
        }
        let lack = match missing {
            Missing::Kind(name) => Lack::Kind(name),
            Missing::Card(oracle_id) => match card(conn, &oracle_id)? {
                Some(card) => Lack::Card {
                    card: Box::new(card),
                    owned: owned(conn, &oracle_id)?,
                },
                // Newer than the catalog.
                None => continue,
            },
        };
        found.near.push(Near {
            lack,
            total: combos.len() as u32,
            combos: (combos.into_iter().take(MAX_WITH))
                .map(combo)
                .collect::<Result<_, _>>()?,
        });
    }
    Ok(found)
}

/// The combos of two cards and nothing else in a deck's main deck, commanders
/// and companion that make a loop, a lock or a win, the most popular first:
/// those Commander's [brackets](crate::bracket) are about. Much quicker than
/// [`find`].
pub fn pairs(store: &Store, list: &DeckList) -> Result<Vec<Combo>, Error> {
    let deck = Cards::new(list);
    let _snapshot = store.snapshot()?;
    let mut found = Vec::new();
    for row in store.pairs(&deck.copies, &deck.commanders)? {
        let candidate = Candidate {
            row,
            kinds: Vec::new(),
            check: Vec::new(),
        };
        let combo = candidate.describe(store, &deck)?;
        if combo.results.iter().any(|result| decides(result)) {
            found.push(combo);
        }
    }
    Ok(found)
}

/// Whether something a combo does is a loop, a lock or a win, going by how
/// Commander Spellbook names them. The rest is strong, such as putting every
/// creature of the library onto the battlefield, but the game goes on.
fn decides(result: &str) -> bool {
    let result = result.to_lowercase();
    let has = |part: &str| result.contains(part);
    // "Near-infinite" and "infinitely" too. A game that's a draw is a loop
    // nobody can stop.
    let is_loop = has("infinite") || has("draw the game");
    let is_lock = result == "lock"
        || is_land_denial(&result)
        // By controlling them.
        || has("on each of their turns");
    let is_win = has("win the game")
        || (has("lose the game") || has("loses the game")) && !has("can't lose")
        // As good as one.
        || has("exile") && has("opponent's library");
    is_loop || is_lock || is_win
}

/// By Commander Spellbook's name for it.
fn is_land_denial(result: &str) -> bool {
    result.eq_ignore_ascii_case("mass land denial")
}

/// The printing to show of a card that isn't in the deck.
fn card(conn: &Connection, oracle_id: &str) -> rusqlite::Result<Option<CardSummary>> {
    use rusqlite::OptionalExtension as _;
    let Some(id) = search::default_printing(conn, oracle_id)? else {
        return Ok(None);
    };
    conn.prepare_cached(&format!(
        "SELECT {SUMMARY_COLUMNS} FROM cards c LEFT JOIN card_images i ON i.card_id = c.id
         WHERE c.id = ?1"
    ))?
    .query_row([id], summary_row)
    .optional()
}

fn owned(conn: &Connection, oracle_id: &str) -> rusqlite::Result<u32> {
    match collection::owned_counts(conn, &[oracle_id]) {
        Ok(counts) => Ok(counts.get(oracle_id).copied().unwrap_or(0)),
        Err(collection::Error::Db(e)) => Err(e),
        Err(e) => unreachable!("counting copies: {e}"),
    }
}

/// The cards a deck is played with, by Oracle id.
struct Cards<'a> {
    copies: HashMap<&'a str, u32>,
    commanders: BTreeSet<&'a str>,
    /// Those the catalog has.
    shown: HashMap<&'a str, &'a CardSummary>,
    /// The colors its cards can have: the commanders', or else those that are
    /// in it.
    identity: u8,
}

impl<'a> Cards<'a> {
    fn new(list: &'a DeckList) -> Self {
        let played = |c: &&DeckCard| !matches!(c.board, Board::Sideboard | Board::Maybe);
        let mut cards = Cards {
            copies: HashMap::new(),
            commanders: BTreeSet::new(),
            shown: HashMap::new(),
            identity: 0,
        };
        let mut all = 0;
        for card in list.cards.iter().filter(played) {
            let id = card.oracle_id.as_str();
            *cards.copies.entry(id).or_default() += card.quantity;
            if let Some(shown) = &card.card {
                cards.shown.entry(id).or_insert(shown);
            }
            all |= card.color_identity;
            if card.board == Board::Commander {
                cards.commanders.insert(id);
                cards.identity |= card.color_identity;
            }
        }
        if cards.commanders.is_empty() {
            cards.identity = all;
        }
        cards
    }
}

/// Which of the deck's cards are of a kind, looked up once.
struct Kinds<'a> {
    conn: &'a Connection,
    deck: &'a Cards<'a>,
    /// The deck's cards, as a JSON array.
    ids: String,
    /// By the kind's id. `None` if there's no telling.
    known: HashMap<i64, Option<Vec<String>>>,
}

impl<'a> Kinds<'a> {
    fn new(conn: &'a Connection, deck: &'a Cards<'a>) -> Self {
        let ids: Vec<&str> = deck.copies.keys().copied().collect();
        Kinds {
            conn,
            deck,
            ids: serde_json::Value::from(ids).to_string(),
            known: HashMap::new(),
        }
    }

    /// How many cards the deck lacks of what a combo needs of a kind, besides
    /// the copies it needs by name, which are `used`. `None` if there's no
    /// telling.
    fn short(
        &mut self,
        kind: i64,
        query: Option<&str>,
        need: &store::Need,
        used: &[(String, u32)],
    ) -> Result<Option<u32>, Error> {
        if !self.known.contains_key(&kind) {
            let cards = match query {
                Some(query) => self.search(query)?,
                None => None,
            };
            self.known.insert(kind, cards);
        }
        let Some(cards) = &self.known[&kind] else {
            return Ok(None);
        };
        let left = |id: &String| {
            let used = used.iter().find(|(card, _)| card == id);
            self.deck.copies[id.as_str()] - used.map_or(0, |(_, copies)| *copies)
        };
        let copies: u32 = (cards.iter())
            .filter(|id| !need.commander || self.deck.commanders.contains(id.as_str()))
            .map(left)
            .sum();
        Ok(Some(need.quantity.saturating_sub(copies)))
    }

    /// The deck's cards a query finds; `None` for one that can't be run, such
    /// as by Scryfall's tags.
    fn search(&self, query: &str) -> Result<Option<Vec<String>>, Error> {
        let (filter, mut params) = match search::card_filter(query) {
            Ok(filter) => filter,
            Err(search::Error::Parse(_)) => return Ok(None),
            Err(search::Error::Db(e)) => return Err(e.into()),
        };
        params.push(self.ids.clone().into());
        let mut stmt = self.conn.prepare(&format!(
            "SELECT DISTINCT cards.oracle_id FROM cards
             WHERE cards.oracle_id IN (SELECT value FROM json_each(?{})) AND {filter}",
            params.len()
        ))?;
        let cards = stmt
            .query_map(rusqlite::params_from_iter(params), |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        Ok(Some(cards))
    }
}
