//! Copies of the user database, made next to it before something that could go
//! wrong with it: `user-before-<why>-<Unix ms>.sqlite`.

use std::fs::{self, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};

use rusqlite::{Connection, ErrorCode};

use crate::ids;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("{0}")]
    Db(#[from] rusqlite::Error),
    #[error("{0}")]
    File(#[from] io::Error),
}

impl Error {
    /// Whether making room would help.
    pub fn is_disk_full(&self) -> bool {
        match self {
            Error::Db(e) => e.sqlite_error_code() == Some(ErrorCode::DiskFull),
            Error::File(e) => e.kind() == io::ErrorKind::StorageFull,
        }
    }
}

/// The file of `conn`'s own database, unless it's in memory.
pub fn file(conn: &Connection) -> Option<PathBuf> {
    conn.path().filter(|p| !p.is_empty()).map(PathBuf::from)
}

/// Copy the database at `path`, which `conn` has open, as it was last
/// committed: changes still in its write-ahead log included. `why` goes in the
/// name.
///
/// Must not be called inside a transaction of `conn`.
pub fn copy(conn: &Connection, path: &Path, why: &str) -> Result<PathBuf, Error> {
    let copy = path.with_file_name(format!("{}{}.sqlite", prefix(path, why), ids::now_ms()));
    let written = write(conn, &copy);
    if written.is_err() {
        // Half a copy, if anything.
        let _ = fs::remove_file(&copy);
    }
    written.map(|()| copy)
}

fn write(conn: &Connection, to: &Path) -> Result<(), Error> {
    conn.execute("VACUUM main INTO ?1", [to.to_string_lossy()])?;
    // SQLite leaves that to the system. What the copy is for may be written to
    // the disk before it.
    OpenOptions::new().write(true).open(to)?.sync_all()?;
    Ok(())
}

/// Delete all but the `count` newest copies of the database at `path` that were
/// made for the same reason.
pub fn keep_newest(path: &Path, why: &str, count: usize) {
    let mut copies = copies(path, why);
    copies.sort_by_key(|(made, _)| std::cmp::Reverse(*made));
    for (_, copy) in copies.into_iter().skip(count) {
        // It's only in the way. The next time tries again.
        let _ = fs::remove_file(copy);
    }
}

/// When each copy was made, and where it is.
fn copies(path: &Path, why: &str) -> Vec<(i64, PathBuf)> {
    let prefix = prefix(path, why);
    let made = |name: &str| -> Option<i64> {
        (name.strip_prefix(&prefix)?.strip_suffix(".sqlite")?)
            .parse()
            .ok()
    };
    let dir = match path.parent() {
        Some(dir) if !dir.as_os_str().is_empty() => dir,
        _ => Path::new("."),
    };
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    (entries.flatten())
        .filter_map(|entry| Some((made(entry.file_name().to_str()?)?, entry.path())))
        .collect()
}

fn prefix(path: &Path, why: &str) -> String {
    let stem = path
        .file_stem()
        .map_or_else(|| "user".into(), |s| s.to_string_lossy());
    format!("{stem}-before-{why}-")
}
