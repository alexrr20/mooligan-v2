//! Keeping the catalog up to date without being asked: the cards every day,
//! the price history every week.
//!
//! [`State`] says what's due, by what the catalog's `meta` has about the last
//! update, the last look that found nothing new and the last failure. So it
//! carries on where it was after a restart, and an import by `scrollrack` counts
//! too. [`update`] gets one [`Part`] and imports it, each in one transaction:
//! whoever reads the catalog meanwhile has the old one until the new one is
//! complete, and keeps it if that fails.

use std::fs::{self, File, OpenOptions, TryLockError};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rusqlite::{Connection, OptionalExtension as _};

use crate::catalog::{self, BulkKind, Bytes};
use crate::prices::{self, Files};
use crate::{db, drops};

#[cfg(test)]
mod tests;

const HOUR: i64 = 60 * 60;
const DAY: i64 = 24 * HOUR;
/// How long after a look that found nothing new to look again.
const LOOK_AGAIN: i64 = 6 * HOUR;
/// How long after a first failure to try again; four times that after each
/// further one, but at most a day.
const RETRY: i64 = 15 * 60;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    Catalog(#[from] catalog::Error),
    #[error("the card data is already being updated by another Scroll Rack")]
    Busy,
    #[error("can't lock the card catalog: {0}")]
    Lock(std::io::Error),
    #[error("the card catalog is from a newer version of Scroll Rack")]
    Newer,
}

impl From<rusqlite::Error> for Error {
    fn from(e: rusqlite::Error) -> Self {
        Error::Catalog(e.into())
    }
}

/// What's updated on its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Part {
    /// The cards with today's prices, the sets and the Secret Lair drops.
    Cards,
    /// The price history.
    Prices,
}

impl Part {
    /// In the order to update them in: prices are kept of cards there are.
    pub const ALL: [Part; 2] = [Part::Cards, Part::Prices];

    /// How old it may get. The history has 90 days, so it needn't be fetched
    /// every day to have no gaps.
    fn max_age(self) -> i64 {
        match self {
            Part::Cards => DAY,
            Part::Prices => 7 * DAY,
        }
    }

    /// What its `meta` rows start with.
    fn key(self) -> &'static str {
        match self {
            Part::Cards => "catalog",
            Part::Prices => "prices",
        }
    }
}

/// How the updates of a part went. Times are Unix seconds.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Record {
    /// The last import, by whichever program.
    imported_at: Option<i64>,
    /// When there was last nothing new.
    checked_at: Option<i64>,
    failed_at: Option<i64>,
    /// Failures in a row.
    failures: u32,
}

impl Record {
    fn read(conn: &Connection, part: Part) -> rusqlite::Result<Self> {
        let number = |name: &str| -> rusqlite::Result<Option<i64>> {
            Ok(meta(conn, &format!("{}.{name}", part.key()))?.and_then(|v| v.parse().ok()))
        };
        Ok(Record {
            imported_at: number("imported_at")?,
            checked_at: number("checked_at")?,
            failed_at: number("failed_at")?,
            failures: number("failures")?.map_or(0, |n| n.try_into().unwrap_or(0)),
        })
    }

    /// The last time it worked.
    fn worked_at(&self) -> Option<i64> {
        self.imported_at.max(self.checked_at)
    }

    /// When it failed, unless it worked since.
    fn failing_since(&self) -> Option<i64> {
        self.failed_at
            .filter(|_| self.failures > 0 && self.failed_at >= self.worked_at())
    }

    /// Seconds until it's due, 0 if it is.
    fn wait(&self, part: Part, now: i64) -> i64 {
        let (since, wait) = if let Some(failed_at) = self.failing_since() {
            let times = 4i64.pow(self.failures.saturating_sub(1).min(5));
            (failed_at, (RETRY * times).min(DAY))
        } else if self.checked_at > self.imported_at {
            (self.checked_at.unwrap_or(0), LOOK_AGAIN)
        } else if let Some(imported_at) = self.imported_at {
            (imported_at, part.max_age())
        } else {
            return 0;
        };
        // In the future, the clock was changed: don't wait for it.
        let passed = now - since;
        if passed < 0 {
            0
        } else {
            (wait - passed).max(0)
        }
    }
}

/// How the updates of a catalog went.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct State {
    cards: Record,
    prices: Record,
    /// When the sets and the drops were last imported, which `scrollrack sets`
    /// does without the cards. It has no say in what's due.
    sets: [Option<i64>; 2],
}

/// When each thing in a catalog was last imported.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Imported {
    parts: [Option<i64>; 2],
    sets: [Option<i64>; 2],
}

impl State {
    pub fn read(conn: &Connection) -> rusqlite::Result<Self> {
        let time = |key: &str| -> rusqlite::Result<Option<i64>> {
            Ok(meta(conn, key)?.and_then(|v| v.parse().ok()))
        };
        Ok(State {
            cards: Record::read(conn, Part::Cards)?,
            prices: Record::read(conn, Part::Prices)?,
            sets: [
                time("catalog.sets_imported_at")?,
                time("catalog.drops_imported_at")?,
            ],
        })
    }

    fn record(&self, part: Part) -> &Record {
        match part {
            Part::Cards => &self.cards,
            Part::Prices => &self.prices,
        }
    }

    /// Something else than before means that the catalog has changed.
    pub fn imported(&self) -> Imported {
        Imported {
            parts: Part::ALL.map(|part| self.record(part).imported_at),
            sets: self.sets,
        }
    }

    /// What to update at `now` (Unix seconds).
    pub fn due(&self, now: i64) -> Vec<Part> {
        let mut due = Part::ALL.to_vec();
        due.retain(|part| self.record(*part).wait(*part, now) == 0);
        due
    }

    /// How long it is until something is due.
    pub fn next(&self, now: i64) -> Duration {
        let waits = Part::ALL.map(|part| self.record(part).wait(part, now));
        Duration::from_secs(waits.into_iter().min().unwrap_or(0).unsigned_abs())
    }

    /// What to update when the user asks for it. The price history is as good as
    /// it gets for the day once it was imported.
    pub fn wanted(&self, now: i64) -> Vec<Part> {
        let day = |at: i64| at.div_euclid(DAY);
        let done = self
            .prices
            .imported_at
            .is_some_and(|at| day(at) == day(now));
        match done {
            true => vec![Part::Cards],
            false => Part::ALL.to_vec(),
        }
    }
}

/// Unix seconds.
pub fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

/// Where the data is from: [`Online`], outside of tests. All of these put files
/// in a directory, and may find them there already.
pub trait Source {
    /// The current card file, `None` if that's still the one called `have`.
    /// Tells `progress` how far the download is, if there is one.
    fn cards(
        &self,
        kind: BulkKind,
        have: Option<&str>,
        dir: &Path,
        progress: &mut dyn FnMut(Bytes),
    ) -> Result<Option<PathBuf>, catalog::Error>;
    fn sets(&self, dir: &Path) -> Result<PathBuf, catalog::Error>;
    fn drops(&self, dir: &Path) -> Result<PathBuf, catalog::Error>;
    fn prices(&self, dir: &Path) -> Result<Files, catalog::Error>;
}

/// Scryfall for the cards and sets, MTGJSON for the rest.
pub struct Online;

impl Source for Online {
    fn cards(
        &self,
        kind: BulkKind,
        have: Option<&str>,
        dir: &Path,
        progress: &mut dyn FnMut(Bytes),
    ) -> Result<Option<PathBuf>, catalog::Error> {
        catalog::download_newer(kind, have, dir, progress)
    }

    fn sets(&self, dir: &Path) -> Result<PathBuf, catalog::Error> {
        catalog::download_sets(dir)
    }

    fn drops(&self, dir: &Path) -> Result<PathBuf, catalog::Error> {
        drops::download(dir)
    }

    fn prices(&self, dir: &Path) -> Result<Files, catalog::Error> {
        prices::download(dir)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage {
    /// How far is only known of the cards.
    Downloading(Bytes),
    Importing,
}

/// Held until dropped: only one program at a time downloads and imports.
#[must_use = "the lock is let go of when this is dropped"]
pub struct Lock {
    _file: File,
}

/// Take the lock for the catalog at `path`, or fail with [`Error::Busy`]. It's an
/// advisory lock on a file next to it, which the system lets go of when the
/// holder exits, crashes included.
pub fn lock(path: &Path) -> Result<Lock, Error> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir).map_err(Error::Lock)?;
    }
    let mut name = path.as_os_str().to_owned();
    name.push(".update-lock");
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(PathBuf::from(name))
        .map_err(Error::Lock)?;
    match file.try_lock() {
        Ok(()) => Ok(Lock { _file: file }),
        Err(TryLockError::WouldBlock) => Err(Error::Busy),
        Err(TryLockError::Error(e)) => Err(Error::Lock(e)),
    }
}

/// Get `part` from `source` and import it into the catalog at `path`, keeping the
/// files next to it. The catalog is made if there's none, and upgraded if it's
/// from an older version. Whether there was anything new. How it went is remembered
/// for [`State`], except for [`Error::Busy`].
///
/// Takes a while: run it in the background.
pub fn update(
    path: &Path,
    source: &dyn Source,
    part: Part,
    mut stage: impl FnMut(Stage),
) -> Result<bool, Error> {
    let _lock = lock(path)?;
    let version = |conn: &Connection| -> rusqlite::Result<usize> {
        conn.query_row("PRAGMA user_version", [], |r| r.get(0))
    };
    let found = version(&Connection::open(path)?)?;
    if found > db::SCHEMA_VERSION {
        return Err(Error::Newer);
    }
    let mut conn = db::open(path)?;
    let dir = match path.parent() {
        Some(dir) if !dir.as_os_str().is_empty() => dir,
        _ => Path::new("."),
    };
    let before = Record::read(&conn, part)?;
    let result = match part {
        Part::Cards => update_cards(&mut conn, source, dir, &mut stage),
        Part::Prices => update_prices(&mut conn, source, dir, &mut stage),
    };
    if let Err(e) = remember(&conn, part, &before, result.is_ok(), now()) {
        eprintln!("can't note how updating the card data went: {e}");
    }
    Ok(result?)
}

fn update_cards(
    conn: &mut Connection,
    source: &dyn Source,
    dir: &Path,
    stage: &mut impl FnMut(Stage),
) -> Result<bool, catalog::Error> {
    let mut downloading = |bytes| stage(Stage::Downloading(bytes));
    downloading(Bytes::default());
    let have = meta(conn, "catalog.source_file")?;
    // More of the same: a catalog with every language keeps them.
    let kind = match have.as_deref().and_then(BulkKind::of_file) {
        Some(kind) => kind,
        None => kind_of_cards(conn)?,
    };
    let cards = source.cards(kind, have.as_deref(), dir, &mut downloading)?;
    // The cards are worth having without these, and there are those from last
    // time.
    let optional = |what: &str, file: Result<PathBuf, catalog::Error>| {
        file.inspect_err(|e| eprintln!("can't get the {what}: {e}"))
            .ok()
    };
    let sets = optional("set list", source.sets(dir)).filter(|file| {
        let name = file.file_name().map(|n| n.to_string_lossy());
        let have = meta(conn, "catalog.sets_source_file").ok().flatten();
        cards.is_some() || name.as_deref() != have.as_deref()
    });
    let drops = (cards.as_ref()).and_then(|_| optional("Secret Lair drops", source.drops(dir)));
    if cards.is_none() && sets.is_none() {
        return Ok(false);
    }

    stage(Stage::Importing);
    if let Some(file) = &cards {
        catalog::import_file(conn, file).inspect_err(|e| discard(e, &[file]))?;
    }
    if let Some(file) = &sets
        && let Err(e) = catalog::import_sets(conn, file)
    {
        eprintln!("can't import the set list: {e}");
        discard(&e, &[file]);
    }
    if let Some(file) = &drops
        && let Err(e) = drops::import(conn, file)
    {
        eprintln!("can't import the Secret Lair drops: {e}");
        discard(&e, &[file]);
    }
    Ok(true)
}

/// The kind of file the cards are from, by the cards: a file that wasn't
/// downloaded here can be called anything.
fn kind_of_cards(conn: &Connection) -> rusqlite::Result<BulkKind> {
    let translated: bool = conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM cards WHERE is_default = 0)",
        [],
        |r| r.get(0),
    )?;
    Ok(match translated {
        true => BulkKind::AllCards,
        false => BulkKind::DefaultCards,
    })
}

fn update_prices(
    conn: &mut Connection,
    source: &dyn Source,
    dir: &Path,
    stage: &mut impl FnMut(Stage),
) -> Result<bool, catalog::Error> {
    stage(Stage::Downloading(Bytes::default()));
    let files = source.prices(dir)?;
    stage(Stage::Importing);
    prices::import(conn, &files)
        .inspect_err(|e| discard(e, &[&files.prices, &files.identifiers]))?;
    Ok(true)
}

/// Delete downloads that turned out broken. They'd be found and used again.
fn discard(e: &catalog::Error, files: &[&PathBuf]) {
    use catalog::Error::{Format, Io, Json, JsonLine};
    if matches!(e, Format(_) | Io(_) | Json(_) | JsonLine { .. }) {
        for file in files {
            let _ = fs::remove_file(file);
        }
    }
}

/// Note for [`State`] how an update that ended at `now` went.
fn remember(
    conn: &Connection,
    part: Part,
    before: &Record,
    worked: bool,
    now: i64,
) -> rusqlite::Result<()> {
    let set = |name: &str, value: i64| {
        conn.execute(
            "INSERT OR REPLACE INTO meta (key, value) VALUES (?1, ?2)",
            [format!("{}.{name}", part.key()), value.to_string()],
        )
    };
    if worked {
        // An import has noted itself.
        if Record::read(conn, part)?.imported_at == before.imported_at {
            set("checked_at", now)?;
        }
        set("failures", 0)?;
    } else {
        let failures = match before.failing_since() {
            Some(_) => before.failures.saturating_add(1),
            None => 1,
        };
        set("failed_at", now)?;
        set("failures", failures.into())?;
    }
    Ok(())
}

fn meta(conn: &Connection, key: &str) -> rusqlite::Result<Option<String>> {
    conn.query_row("SELECT value FROM meta WHERE key = ?1", [key], |r| r.get(0))
        .optional()
}
