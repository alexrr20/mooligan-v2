//! Blocking access to the local card catalog, shared by the views.
//!
//! Every method here does SQLite work and must run off the UI thread (views
//! call them inside `cx.background_spawn`). The connection is `Send` but not
//! `Sync`, so it sits behind a mutex; searches take tens of milliseconds, so
//! contention between the search box and an open card is negligible.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::ops::Range;
use std::panic::{self, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use rusqlite::Connection;
use scrollrack_core::cards::{self, CardDetail};
use scrollrack_core::catalog::{self, Info};
use scrollrack_core::db;
use scrollrack_core::model::CardSummary;
use scrollrack_core::prices::{self, PriceSeries};
use scrollrack_core::refresh;
use scrollrack_core::search::{self, SearchOptions};
use scrollrack_core::sets::{self, CardSet, Featured};

/// Maximum number of results shown in the grid.
pub const RESULT_LIMIT: usize = 120;

#[derive(Clone)]
pub struct Catalog {
    conn: Arc<Mutex<Connection>>,
}

/// Why the catalog couldn't be opened; shown on the start screen.
#[derive(Debug, Clone)]
pub enum OpenError {
    Missing(PathBuf),
    Empty(PathBuf),
    /// From an older version of the app.
    Outdated(PathBuf),
    Failed(PathBuf, String),
}

pub struct SearchResults {
    /// At most [`RESULT_LIMIT`] cards.
    pub cards: Arc<[CardSummary]>,
    /// More cards matched than are shown.
    pub truncated: bool,
    pub elapsed: Duration,
}

pub enum SearchError {
    /// Invalid query; `range` is the byte range of the query to highlight.
    Parse {
        message: String,
        range: Range<usize>,
    },
    Other(String),
}

/// What's shown of an open card: one printing plus all printings of the card.
pub struct CardPage {
    pub card: CardDetail,
    /// The sets of all the printings that the set list has, by code.
    pub sets: HashMap<String, CardSet>,
    pub printings: Vec<CardSummary>,
    /// The printing's price history; empty until there is one.
    pub prices: Vec<PriceSeries>,
}

impl Catalog {
    /// Open an existing, imported catalog read-only. Never creates or
    /// modifies the database file.
    pub fn open(path: &Path) -> Result<Self, OpenError> {
        if !path.is_file() {
            return Err(OpenError::Missing(path.to_path_buf()));
        }
        let failed = |e: rusqlite::Error| OpenError::Failed(path.to_path_buf(), e.to_string());
        let conn = db::open_read_only(path).map_err(|e| match e {
            // Not more than a file yet.
            db::OpenError::SchemaVersion { found: 0, .. } => OpenError::Empty(path.to_path_buf()),
            db::OpenError::SchemaVersion { found, expected } if found < expected => {
                OpenError::Outdated(path.to_path_buf())
            }
            db::OpenError::SchemaVersion { .. } => OpenError::Failed(
                path.to_path_buf(),
                "it's from a newer version of Scroll Rack".to_string(),
            ),
            db::OpenError::Db(e) => failed(e),
        })?;
        let has_cards: bool = conn
            .query_row("SELECT EXISTS (SELECT 1 FROM cards)", [], |r| r.get(0))
            .map_err(failed)?;
        if !has_cards {
            return Err(OpenError::Empty(path.to_path_buf()));
        }
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
        })
    }

    /// A catalog in memory, for tests.
    #[cfg(test)]
    pub fn from_connection(conn: Connection) -> Self {
        Self {
            conn: Arc::new(Mutex::new(conn)),
        }
    }

    pub fn search(&self, query: &str) -> Result<SearchResults, SearchError> {
        let started = Instant::now();
        let opts = SearchOptions {
            limit: RESULT_LIMIT,
            all_prints: false,
            ..Default::default()
        };
        let conn = self.lock();
        let results = guard(|| search::search(&conn, query, &opts)).map_err(|e| match e {
            Guarded::Err(search::Error::Parse(p)) => SearchError::Parse {
                message: p.message,
                range: p.offset..p.offset + p.len,
            },
            other => SearchError::Other(other.to_string()),
        })?;
        Ok(SearchResults {
            cards: results.cards.into(),
            truncated: results.has_more,
            elapsed: started.elapsed(),
        })
    }

    /// One printing and its siblings, or `None` if `id` isn't in the catalog.
    pub fn card_page(&self, id: &str) -> Result<Option<CardPage>, String> {
        let conn = self.lock();
        let Some(card) = guard(|| cards::card(&conn, id)).map_err(|e| e.to_string())? else {
            return Ok(None);
        };
        let printings = match &card.oracle_id {
            Some(oracle_id) => {
                guard(|| cards::printings(&conn, oracle_id)).map_err(|e| e.to_string())?
            }
            None => Vec::new(),
        };
        // The rest is optional: don't lose the card over it.
        let codes: HashSet<&str> = (printings.iter())
            .map(|p| p.set_code.as_str())
            .chain([card.set_code.as_str()])
            .collect();
        let sets = guard(|| {
            (codes.into_iter())
                .filter_map(|code| sets::get(&conn, code).transpose())
                .map(|set| set.map(|set| (set.code.clone(), set)))
                .collect()
        })
        .inspect_err(|e| eprintln!("card {id}: can't load its sets: {e}"))
        .unwrap_or_default();
        let prices = guard(|| prices::history(&conn, id))
            .inspect_err(|e| eprintln!("card {id}: can't load price history: {e}"))
            .unwrap_or_default();
        Ok(Some(CardPage {
            card,
            sets,
            printings,
            prices,
        }))
    }

    pub fn info(&self) -> Result<Info, String> {
        let conn = self.lock();
        guard(|| catalog::info(&conn)).map_err(|e| e.to_string())
    }

    /// How keeping it up to date went.
    pub fn refresh_state(&self) -> Result<refresh::State, String> {
        let conn = self.lock();
        guard(|| refresh::State::read(&conn)).map_err(|e| e.to_string())
    }

    /// Every set and Secret Lair drop, see [`sets::with_drops`].
    pub fn sets_and_drops(&self) -> Result<Vec<CardSet>, String> {
        let conn = self.lock();
        guard(|| sets::with_drops(&conn)).map_err(|e| e.to_string())
    }

    /// Every set, newest first.
    pub fn sets(&self) -> Result<Vec<CardSet>, String> {
        let conn = self.lock();
        guard(|| sets::list(&conn)).map_err(|e| e.to_string())
    }

    /// The next and latest big sets, see [`sets::featured`].
    pub fn featured_sets(&self, today: i32, limit: usize) -> Result<Vec<Featured>, String> {
        let conn = self.lock();
        guard(|| sets::featured(&conn, today, limit)).map_err(|e| e.to_string())
    }

    /// What there is of a set now, if it's still known, and every card in it,
    /// see [`sets::cards`].
    pub fn set_page(&self, set: &CardSet) -> Result<(Option<CardSet>, Vec<CardSummary>), String> {
        let conn = self.lock();
        guard(|| Ok::<_, rusqlite::Error>((sets::current(&conn, set)?, sets::cards(&conn, set)?)))
            .map_err(|e| e.to_string())
    }

    fn lock(&self) -> MutexGuard<'_, Connection> {
        // A panic while holding the lock (see `guard`) leaves the connection
        // itself in a usable state, so poisoning is ignored.
        self.conn.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// An error from the core, or a panic caught while calling it.
pub(crate) enum Guarded<E> {
    Err(E),
    Panic(String),
}

impl<E: fmt::Display> fmt::Display for Guarded<E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Guarded::Err(e) => e.fmt(f),
            Guarded::Panic(msg) => write!(f, "internal error: {msg}"),
        }
    }
}

/// Run a core call, turning a panic into an error so one bad card (or an
/// unimplemented function) doesn't take the whole app down.
pub(crate) fn guard<T, E>(f: impl FnOnce() -> Result<T, E>) -> Result<T, Guarded<E>> {
    match panic::catch_unwind(AssertUnwindSafe(f)) {
        Ok(result) => result.map_err(Guarded::Err),
        Err(payload) => {
            let msg = payload
                .downcast_ref::<&str>()
                .map(|s| s.to_string())
                .or_else(|| payload.downcast_ref::<String>().cloned())
                .unwrap_or_else(|| "panic".to_string());
            Err(Guarded::Panic(msg))
        }
    }
}
