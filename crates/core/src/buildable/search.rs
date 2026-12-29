//! Looking for decks on Archidekt, a request at a time.

use std::collections::{HashSet, VecDeque};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use rusqlite::Connection;

use super::odds::{Odds, Pick};
use super::store::{Card, Listed};
use super::{Error, FORMAT, Pool, Store};
use crate::deck_sites::{self, Having, Listing, SiteDeck};
use crate::decklist;
use crate::legality;
use crate::model::Board;
use crate::sync::Db;

/// Cards a search looks for decks with. Most of its time goes to waiting
/// between these.
const CARDS: usize = 6;
/// Decks it reads after each, while it has to wait anyway. It reads the rest
/// after the last.
const DECKS_BETWEEN: usize = 6;
/// Decks that promise less than this part of the best one so far aren't read.
/// All others are. For a collection of 400 cards it left out none with 30% of
/// their cards in it, when the best had 44%. For one of 1,500, where the best
/// had 56%, it left out none with half of them, and few with 40%; with 0.6,
/// that one would take twice as many.
const WORTH: f64 = 0.65;
/// Cards in a deck of the format. Half-made ones have few cards to miss.
const DECK_SIZE: u32 = 100;

/// Where the decks are.
pub trait Site {
    /// See [`deck_sites::popular`].
    fn popular(&self, having: &Having) -> Result<Vec<Listing>, deck_sites::Error>;
    fn deck(&self, id: i64) -> Result<SiteDeck, deck_sites::Error>;
}

impl<T: Site + ?Sized> Site for Arc<T> {
    fn popular(&self, having: &Having) -> Result<Vec<Listing>, deck_sites::Error> {
        (**self).popular(having)
    }

    fn deck(&self, id: i64) -> Result<SiteDeck, deck_sites::Error> {
        (**self).deck(id)
    }
}

/// The site itself, asked no faster than it takes for long. Waits on the
/// calling thread.
pub struct Archidekt;

/// When the last request was, and the last one for a list of decks.
static ASKED: Mutex<(Option<Instant>, Option<Instant>)> = Mutex::new((None, None));

impl Archidekt {
    const PAUSE: Duration = Duration::from_secs(1);
    /// Around ten of these in a minute are too many.
    const SEARCH_PAUSE: Duration = Duration::from_secs(8);

    /// Returns once there can be another request. Everyone waits in line.
    fn take_turn(search: bool) {
        let mut asked = ASKED.lock().unwrap_or_else(PoisonError::into_inner);
        let after = |last: Option<Instant>, pause| {
            last.map_or(Duration::ZERO, |last| {
                Duration::saturating_sub(pause, last.elapsed())
            })
        };
        let mut wait = after(asked.0, Self::PAUSE);
        if search {
            wait = wait.max(after(asked.1, Self::SEARCH_PAUSE));
        }
        std::thread::sleep(wait);
        let now = Some(Instant::now());
        asked.0 = now;
        if search {
            asked.1 = now;
        }
    }
}

impl Site for Archidekt {
    fn popular(&self, having: &Having) -> Result<Vec<Listing>, deck_sites::Error> {
        Self::take_turn(true);
        deck_sites::popular(having)
    }

    fn deck(&self, id: i64) -> Result<SiteDeck, deck_sites::Error> {
        Self::take_turn(false);
        deck_sites::fetch(&deck_sites::archidekt(id))
    }
}

/// How far a search is.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Progress {
    /// What the decks have that it looked for last; none before the first
    /// request.
    pub having: Option<Having>,
    /// Which one that is, from 1, of `all`.
    pub nth: usize,
    pub all: usize,
    /// Decks that weren't found for these cards before.
    pub found: u32,
    /// Decks worth reading that weren't yet, of those listed so far.
    pub to_read: usize,
}

/// Looks for decks on the site and keeps them in the store.
pub struct Search<S> {
    site: S,
    store: Store,
    pool: Pool,
    odds: Odds,
    looking: Looking,
    /// Decks worth reading, the most promising first.
    decks: VecDeque<Listing>,
    /// How many of them to read before looking for others, if there are any
    /// to look for.
    before_next: usize,
    progress: Progress,
}

/// What for, still.
enum Looking {
    Cards(VecDeque<Pick>),
    Commander(Option<String>),
}

impl Looking {
    fn more(&self) -> bool {
        match self {
            Looking::Cards(cards) => !cards.is_empty(),
            Looking::Commander(name) => name.is_some(),
        }
    }
}

impl<S: Site> Search<S> {
    /// For decks that can be built from `pool`. `conn` is the user's database.
    pub fn new(site: S, store: Store, conn: &Connection, pool: Pool) -> Result<Self, Error> {
        let odds = Odds::new(conn, &pool)?;
        let mut picks = odds.picks(&store.searched()?, CARDS);
        if picks.is_empty() {
            // Around again.
            picks = odds.picks(&HashSet::new(), CARDS);
        }
        let all = picks.len();
        let looking = Looking::Cards(picks.into());
        Ok(Self::of(site, store, pool, odds, looking, all))
    }

    /// Only for those led by one card, by its full name.
    pub fn led_by(
        site: S,
        store: Store,
        conn: &Connection,
        pool: Pool,
        commander: &str,
    ) -> Result<Self, Error> {
        let odds = Odds::new(conn, &pool)?;
        let looking = Looking::Commander(Some(commander.to_string()));
        Ok(Self::of(site, store, pool, odds, looking, 1))
    }

    fn of(site: S, store: Store, pool: Pool, odds: Odds, looking: Looking, all: usize) -> Self {
        Search {
            site,
            store,
            pool,
            odds,
            looking,
            decks: VecDeque::new(),
            before_next: 0,
            progress: Progress {
                all,
                ..Progress::default()
            },
        }
    }

    pub fn progress(&self) -> &Progress {
        &self.progress
    }

    /// Make the next request, and say if there are more to make. Blocks, but
    /// has the user's database only for a moment.
    ///
    /// What was found before an error is in the store. There's no going on
    /// after one.
    pub fn step(&mut self, db: &impl Db) -> Result<bool, Error> {
        if let Some(wait) = self.store.wait()? {
            return Err(Error::Wait(wait));
        }
        if (self.before_next > 0 || !self.looking.more())
            && let Some(deck) = self.decks.pop_front()
        {
            self.before_next = self.before_next.saturating_sub(1);
            self.read(db, &deck)?;
        } else if !self.look()? {
            return Ok(false);
        }
        self.progress.to_read = self.decks.len();
        Ok(self.looking.more() || !self.decks.is_empty())
    }

    /// Get the next list of decks; `false` if there's none to get.
    fn look(&mut self) -> Result<bool, Error> {
        let (having, card) = match &mut self.looking {
            Looking::Cards(cards) => match cards.pop_front() {
                Some(card) => (Having::Card(card.name), Some(card.oracle_id)),
                None => return Ok(false),
            },
            Looking::Commander(name) => match name.take() {
                Some(name) => (Having::Commander(name), None),
                None => return Ok(false),
            },
        };
        self.before_next = DECKS_BETWEEN;
        self.progress.having = Some(having.clone());
        self.progress.nth += 1;
        let mut listed = self.heard(self.site.popular(&having))?;
        listed.retain(|deck| deck.size == DECK_SIZE);
        if self.progress.nth == 1 {
            self.store.search_with(&self.pool)?;
        }
        self.store.list(&listed, card.as_deref())?;

        let mut all = self.store.listed(|card| self.pool.has(card))?;
        if card.is_none() {
            let of_this: HashSet<i64> = listed.iter().map(|deck| deck.id).collect();
            all.retain(|listed| of_this.contains(&listed.deck.id));
        }
        let mut decks: Vec<(f64, Listed)> = (all.into_iter())
            .map(|listed| (self.odds.promise(&listed.deck, listed.hits), listed))
            .collect();
        decks.sort_by(|a, b| b.0.total_cmp(&a.0).then(a.1.deck.id.cmp(&b.1.deck.id)));
        // Those that were read count too: what's left when all good ones were
        // isn't worth it.
        let least = decks.first().map_or(0., |(best, _)| best * WORTH);
        self.decks.clear();
        for (_, listed) in decks.into_iter().take_while(|(p, _)| *p >= least) {
            match listed.read {
                true => self.find(listed.deck.id)?,
                false => self.decks.push_back(listed.deck),
            }
        }
        Ok(true)
    }

    /// Count a deck that was read.
    fn find(&mut self, deck: i64) -> Result<(), Error> {
        if self.store.find(&self.pool, deck)? {
            self.progress.found += 1;
        }
        Ok(())
    }

    fn read(&mut self, db: &impl Db, listing: &Listing) -> Result<(), Error> {
        use deck_sites::Error::{Empty, NotFound, Unreadable};
        let site_deck = self.site.deck(listing.id);
        let (likes, text) = match self.heard(site_deck) {
            Ok(deck) => (deck.likes, without_sideboard(&deck.text)),
            Err(Error::Site(Empty | NotFound(_) | Unreadable(_))) => {
                return Ok(self.store.put(listing, 0, "", &[])?);
            }
            Err(e) => return Err(e),
        };
        let cards = db.with(|conn| cards(conn, &text))?;
        self.store.put(listing, likes, &text, &cards)?;
        self.find(listing.id)
    }

    /// Remember it if the site had enough.
    fn heard<T>(&self, answer: Result<T, deck_sites::Error>) -> Result<T, Error> {
        if let Err(deck_sites::Error::Busy(_)) = &answer {
            self.store.hold()?;
        }
        Ok(answer?)
    }
}

/// The format has no sideboard, and people keep cards there they might add.
fn without_sideboard(text: &str) -> String {
    let (sideboard, maybe) = (Board::Sideboard.display_name(), Board::Maybe.display_name());
    (text.lines())
        .flat_map(|line| [if line == sideboard { maybe } else { line }, "\n"])
        .collect()
}

/// The cards of a deck; none if it isn't one that can be built: it isn't legal,
/// or has cards the catalog doesn't.
fn cards(conn: &Connection, text: &str) -> Result<Vec<Card>, Error> {
    let mut list = decklist::parse(text);
    // Those that aren't in the deck don't have to be in the catalog either.
    (list.entries).retain(|e| e.board != Board::Maybe && e.quantity > 0);
    let resolved = decklist::resolve(conn, &list)?;
    if !list.errors.is_empty() || !resolved.unresolved.is_empty() {
        return Ok(Vec::new());
    }
    let entries: Vec<legality::Entry> = (resolved.entries.into_iter())
        .map(|e| legality::Entry {
            board: e.entry.board,
            card_id: e.card_id,
            oracle_id: e.oracle_id,
            quantity: e.entry.quantity,
        })
        .collect();
    let issues = legality::check(conn, FORMAT, &entries).map_err(|e| match e {
        legality::Error::Db(e) => Error::Db(e),
        legality::Error::UnknownFormat(_) => unreachable!("it's one of ours"),
    })?;
    if !issues.is_empty() {
        return Ok(Vec::new());
    }
    let mut basic = conn.prepare_cached(
        "SELECT coalesce(type_line, '') LIKE 'Basic %Land%' FROM cards WHERE id = ?1",
    )?;
    let mut cards: Vec<Card> = Vec::new();
    for entry in entries {
        let commander = entry.board == Board::Commander;
        // Basic lands can be in several printings.
        if let Some(card) = cards.iter_mut().find(|c| c.oracle_id == entry.oracle_id) {
            card.quantity = card.quantity.saturating_add(entry.quantity);
            card.commander |= commander;
            continue;
        }
        cards.push(Card {
            basic: basic.query_row([&entry.card_id], |r| r.get(0))?,
            oracle_id: entry.oracle_id,
            card_id: entry.card_id,
            quantity: entry.quantity,
            commander,
        });
    }
    Ok(cards)
}
