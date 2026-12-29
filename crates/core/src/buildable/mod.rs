//! Commander decks of other people that can be built from the user's cards,
//! or nearly: the decks are on Archidekt ([`crate::deck_sites`]), and which
//! ones are looked at depends on the cards.
//!
//! There's no asking Archidekt for decks with these cards, only for those with
//! one card, and reading a deck takes a request. So, in steps:
//!
//! 1. A [`Search`] picks a few cards of the user's that decks are made around
//!    and that have others to go with them, and asks for the most viewed decks
//!    with each.
//! 2. From what the lists say of the decks, it estimates which ones have the
//!    most of the user's cards ([`odds`]), and reads all of those. A deck
//!    that comes up for several cards is a good sign. Everything is kept in a
//!    [`Store`], and the next search goes on with other cards.
//! 3. [`matches`] compares the decks found for the cards with them, and puts
//!    those with the fewest missing first, with a head start for popular ones.
//!    It asks no site, so it can run whenever the collection changes. Once
//!    that has changed a lot, it takes a new search to say which decks go with
//!    it; the ones that were read before and still do are counted right away.
//!
//! Commanders matter only to who asks for the decks of one. Archidekt gets the
//! names of the cards that are looked for, and nothing else of the user's.

mod odds;
mod search;
mod store;
#[cfg(test)]
mod tests;

use std::cmp::Ordering;
use std::collections::HashMap;

use rusqlite::Connection;

pub use search::{Archidekt, Progress, Search, Site};
pub use store::Store;

use crate::decks::price::cheapest;
use crate::decks::shopping::{Missing, listed_name};
use crate::groups::{self, Group, Kind};
use crate::model::Marketplace;
use crate::model::format;
use crate::search::commander_sql;
use crate::{art, deck_sites};
use store::Card;

/// The format of all the decks.
pub const FORMAT: &str = "commander";

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("database error: {0}")]
    Db(#[from] rusqlite::Error),
    #[error(transparent)]
    Group(#[from] groups::Error),
    #[error(transparent)]
    Site(#[from] deck_sites::Error),
    /// There's no building with the cards of a group of those to get.
    #[error("{0} is for cards you want, not ones you have")]
    Wanted(String),
    /// It said so not long ago, and asking again makes it last longer.
    #[error("Archidekt is getting too many requests; try again in {}", minutes(*.0))]
    Wait(u32),
    /// There's no such deck in the store.
    #[error("that deck isn't there anymore")]
    NoDeck,
}

fn minutes(n: u32) -> String {
    match n {
        1 => "a minute".into(),
        n => format!("{n} minutes"),
    }
}

/// The cards to build with, in any printing.
#[derive(Debug, Clone, Default)]
pub struct Pool {
    /// `None` for the whole collection.
    pub group: Option<Group>,
    /// Copies by Oracle id.
    copies: HashMap<String, u32>,
    /// Those of the whole collection: what's in it needs no buying.
    collection: HashMap<String, u32>,
}

impl Pool {
    /// The collection, or a group of owned cards.
    pub fn load(conn: &Connection, group: Option<&str>) -> Result<Pool, Error> {
        let collection = copies(
            conn,
            "SELECT oracle_id, min(sum(quantity), ?1) FROM collection_cards
             WHERE deleted_at IS NULL AND ?2 IS NULL GROUP BY oracle_id",
            None,
        )?;
        let Some(id) = group else {
            return Ok(Pool {
                group: None,
                copies: collection.clone(),
                collection,
            });
        };
        let group =
            groups::group(conn, id)?.ok_or_else(|| groups::Error::NotFound(id.to_string()))?;
        if group.kind == Kind::Wanted {
            return Err(Error::Wanted(group.name));
        }
        let copies = copies(
            conn,
            "SELECT oracle_id, min(sum(quantity), ?1) FROM group_cards
             WHERE deleted_at IS NULL AND group_id = ?2 GROUP BY oracle_id",
            Some(id),
        )?;
        Ok(Pool {
            group: Some(group),
            copies,
            collection,
        })
    }

    pub fn is_empty(&self) -> bool {
        self.copies.is_empty()
    }

    /// What it is in the [`Store`]: the group's id, or nothing.
    fn source(&self) -> &str {
        self.group.as_ref().map_or("", |g| &g.id)
    }

    fn has(&self, oracle_id: &str) -> bool {
        self.copies.contains_key(oracle_id)
    }

    /// How many of the card's copies are in the pool.
    fn covered(&self, card: &Card) -> u32 {
        covered(&self.copies, card)
    }
}

fn covered(copies: &HashMap<String, u32>, card: &Card) -> u32 {
    (copies.get(&card.oracle_id)).map_or(0, |n| card.quantity.min(*n))
}

fn copies(
    conn: &Connection,
    sql: &str,
    group: Option<&str>,
) -> rusqlite::Result<HashMap<String, u32>> {
    conn.prepare_cached(sql)?
        .query_map(rusqlite::params![u32::MAX, group], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })?
        .collect()
}

/// A deck in the store, next to the user's cards.
#[derive(Debug, Clone, PartialEq)]
pub struct Match {
    /// Archidekt's, for [`Store`] and [`missing`].
    pub id: i64,
    pub name: String,
    /// The username of whoever made it.
    pub owner: String,
    /// Of the deck on Archidekt.
    pub views: i64,
    pub likes: i64,
    pub comments: i64,
    /// Their full names.
    pub commanders: Vec<String>,
    pub color_identity: u8,
    /// The first commander's art.
    pub art: Option<String>,
    /// Cards of the deck in the pool. Basic lands count neither here nor in
    /// `needed`: most people have plenty that aren't in their collection.
    pub have: u32,
    pub needed: u32,
    /// Cards that aren't in the pool, but elsewhere in the collection.
    pub elsewhere: u32,
    /// The rest, each in its cheapest printing, as far as prices are known.
    pub cost: f64,
    /// Cards that aren't in `cost`.
    pub unpriced: u32,
}

impl Match {
    /// Rounded down: only a deck that's all there is at 100.
    pub fn percent(&self) -> u32 {
        (self.have * 100).checked_div(self.needed).unwrap_or(0)
    }

    /// Cards to get from somewhere else than the collection.
    pub fn to_buy(&self) -> u32 {
        self.needed - self.have - self.elsewhere
    }

    /// The commanders, by the names on their fronts.
    pub fn led_by(&self) -> String {
        let fronts = self.commanders.iter().map(|name| front(name));
        fronts.collect::<Vec<_>>().join(" and ")
    }

    /// Its page.
    pub fn url(&self) -> String {
        deck_sites::archidekt_page(self.id)
    }

    /// Percent, plus the head start.
    fn score(&self) -> f64 {
        let have = f64::from(self.have) / f64::from(self.needed.max(1));
        have * 100. + POPULAR * popularity(self.views, self.likes, self.comments)
    }

    fn compare(&self, other: &Match) -> Ordering {
        (other.score().total_cmp(&self.score()))
            .then(self.unpriced.cmp(&other.unpriced))
            .then(self.cost.total_cmp(&other.cost))
            .then(other.id.cmp(&self.id))
    }
}

/// What it's worth to be ten times as popular, in percent of the cards: with
/// 5, about four cards.
const POPULAR: f64 = 5.;
/// Views that a like or a comment is worth. Most decks have thousands of views
/// and one like, if any.
const REACTION: f64 = 1_000.;

/// How popular a deck is: one more for ten times as much.
fn popularity(views: i64, likes: i64, comments: i64) -> f64 {
    let count = |n: i64| n.max(0) as f64;
    (10. + count(views) + REACTION * (count(likes) + count(comments))).log10()
}

/// The front of a card, by its full name.
pub fn front(name: &str) -> &str {
    name.split(" // ").next().unwrap_or(name)
}

/// The full names of the commanders in the pool, by name.
pub fn commanders(conn: &Connection, pool: &Pool) -> Result<Vec<String>, Error> {
    // Backgrounds only lead a deck next to someone who has it say so.
    let mut stmt = conn.prepare_cached(&format!(
        "SELECT DISTINCT coalesce(oracle_id, id), name FROM cards
         WHERE is_default = 1 AND digital = 0 AND legal_formats & ?1 != 0
           AND coalesce(type_line, '') NOT LIKE '%Background%' AND {}",
        commander_sql()
    ))?;
    let mut names = Vec::new();
    let mut rows = stmt.query([format::bit(FORMAT).unwrap_or(0)])?;
    while let Some(r) = rows.next()? {
        let oracle_id: String = r.get(0)?;
        if pool.has(&oracle_id) {
            names.push(r.get(1)?);
        }
    }
    names.sort_by_cached_key(|name: &String| crate::model::text::fold(name));
    Ok(names)
}

/// What searches found.
#[derive(Debug, Clone, Default)]
pub struct Found {
    /// Those with the largest part in the pool first, with a head start for
    /// popular ones, then the cheapest to complete.
    pub decks: Vec<Match>,
    /// The cards have changed so much since the last search that what it
    /// found was for others. There are no decks until the next one.
    pub outdated: bool,
}

/// The decks found for `pool`, next to what's in it now. `conn` is the user's
/// database, and prices are those at `market`.
pub fn matches(
    conn: &Connection,
    store: &Store,
    pool: &Pool,
    market: Marketplace,
) -> Result<Found, Error> {
    if store.outdated(pool)? {
        return Ok(Found {
            decks: Vec::new(),
            outdated: true,
        });
    }
    // Most decks lack the same few hundred cards.
    let mut prices: HashMap<String, Option<f64>> = HashMap::new();
    let mut found = Vec::new();
    for deck in store.decks(pool)? {
        let mut m = Match {
            id: deck.id,
            name: deck.name,
            owner: deck.owner,
            views: deck.views,
            likes: deck.likes,
            comments: deck.comments,
            commanders: Vec::new(),
            color_identity: 0,
            art: None,
            have: 0,
            needed: 0,
            elsewhere: 0,
            cost: 0.,
            unpriced: 0,
        };
        for card in &deck.cards {
            if card.commander {
                let (name, identity) = facts(conn, &card.card_id)?;
                m.commanders.push(name);
                m.color_identity |= identity;
                if m.art.is_none() {
                    m.art = art::get(conn, &card.card_id)?.map(|art| art.url);
                }
            }
            if card.basic {
                continue;
            }
            let have = pool.covered(card);
            // Those of a group are in the collection as well.
            let owned = covered(&pool.collection, card).max(have);
            m.needed += card.quantity;
            m.have += have;
            m.elsewhere += owned - have;
            let short = card.quantity - owned;
            if short == 0 {
                continue;
            }
            let price = match prices.get(&card.oracle_id) {
                Some(price) => *price,
                None => {
                    let price = cheapest(conn, &card.oracle_id, market)?;
                    prices.insert(card.oracle_id.clone(), price);
                    price
                }
            };
            match price {
                Some(price) => m.cost += price * f64::from(short),
                None => m.unpriced += short,
            }
        }
        if m.needed > 0 {
            found.push(m);
        }
    }
    found.sort_by(Match::compare);
    Ok(Found {
        decks: found,
        outdated: false,
    })
}

/// What the collection doesn't have of a deck in the store, by name, like
/// [`crate::decks::shopping::missing`].
pub fn missing(
    conn: &Connection,
    store: &Store,
    pool: &Pool,
    id: i64,
    market: Marketplace,
) -> Result<Vec<Missing>, Error> {
    let deck = store.deck(id)?.ok_or(Error::NoDeck)?;
    let mut missing = Vec::new();
    for card in &deck.cards {
        let short = card.quantity - covered(&pool.collection, card).max(pool.covered(card));
        if short > 0 {
            missing.push(Missing {
                name: listed_name(conn, &card.card_id, &facts(conn, &card.card_id)?.0)?,
                card_id: card.card_id.clone(),
                quantity: short,
                needed: card.quantity,
                price: cheapest(conn, &card.oracle_id, market)?,
                basic_land: card.basic,
            });
        }
    }
    missing.sort_by_cached_key(|c| crate::model::text::fold(&c.name));
    Ok(missing)
}

/// A card's full name and color identity. The catalog had it
/// when the deck was read, but may have been replaced.
fn facts(conn: &Connection, card_id: &str) -> rusqlite::Result<(String, u8)> {
    use rusqlite::OptionalExtension as _;
    let found = conn
        .prepare_cached("SELECT name, color_identity FROM cards WHERE id = ?1")?
        .query_row([card_id], |r| Ok((r.get(0)?, r.get(1)?)))
        .optional()?;
    Ok(found.unwrap_or_else(|| ("Unknown card".into(), 0)))
}
