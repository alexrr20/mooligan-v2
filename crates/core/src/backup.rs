//! Copies of the user database, made next to it before something that could go
//! wrong with it: `user-before-<why>-<Unix ms>.sqlite`, for `user.sqlite`.

use std::fs::{self, File, OpenOptions};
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
    let copy = claim(path, why, ids::now_ms())?;
    let written = write(conn, &copy);
    if written.is_err() {
        // Half a copy, if anything.
        let _ = fs::remove_file(&copy);
    }
    written.map(|()| copy)
}

/// An empty file of its own for a copy made at `made`, or as soon after that as
/// there's no other.
fn claim(path: &Path, why: &str, mut made: i64) -> io::Result<PathBuf> {
    let (start, end) = name(path, why);
    loop {
        let copy = path.with_file_name(format!("{start}{made}{end}"));
        match File::create_new(&copy) {
            Ok(_) => return Ok(copy),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => made += 1,
            Err(e) => return Err(e),
        }
    }
}

/// `to` has to be empty.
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
    let (start, end) = name(path, why);
    let made = |name: &str| -> Option<i64> {
        (name.strip_prefix(&start)?.strip_suffix(&end)?)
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

/// What the names of the copies have before and after the time. They end like
/// the database's own, which tells those of `user.sqlite` and `user.db` apart.
fn name(path: &Path, why: &str) -> (String, String) {
    let stem = path
        .file_stem()
        .map_or_else(|| "user".into(), |s| s.to_string_lossy());
    let end = path
        .extension()
        .map_or_else(String::new, |e| format!(".{}", e.to_string_lossy()));
    (format!("{stem}-before-{why}-"), end)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("scrollrack-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn a_copy_never_takes_the_place_of_another() {
        let dir = dir("backup-claim");
        let path = dir.join("user.sqlite");
        let first = claim(&path, "update", 5).unwrap();
        fs::write(&first, "a copy").unwrap();
        let second = claim(&path, "update", 5).unwrap();
        assert_eq!(second, dir.join("user-before-update-6.sqlite"));
        assert_eq!(fs::read_to_string(&first).unwrap(), "a copy");
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_failed_copy_only_removes_itself() {
        let dir = dir("backup-failed");
        let path = dir.join("user.sqlite");
        let conn = Connection::open(&path).unwrap();
        conn.execute_batch("CREATE TABLE t (x); INSERT INTO t VALUES (1)")
            .unwrap();
        let good = copy(&conn, &path, "update").unwrap();
        // Which VACUUM refuses.
        conn.execute_batch("BEGIN").unwrap();
        copy(&conn, &path, "update").unwrap_err();
        let left: Vec<_> = copies(&path, "update").into_iter().map(|c| c.1).collect();
        assert_eq!(left, std::slice::from_ref(&good));
        let rows = Connection::open(&good)
            .unwrap()
            .query_row("SELECT count(*) FROM t", [], |r| r.get::<_, i64>(0));
        assert_eq!(rows.unwrap(), 1);
        drop(conn);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn each_database_keeps_its_own_copies() {
        let dir = dir("backup-names");
        let paths = ["user.sqlite", "user.db", "user.db.sqlite", "user"].map(|n| dir.join(n));
        for path in &paths {
            for made in 1..=3 {
                claim(path, "update", made).unwrap();
            }
        }
        keep_newest(&paths[1], "update", 1);
        let left = paths.each_ref().map(|path| copies(path, "update").len());
        assert_eq!(left, [3, 1, 3, 3]);
        fs::remove_dir_all(&dir).unwrap();
    }
}
