//! One account operation at a time on a user database, across processes.
//!
//! The CLI and the desktop app can use the same database. A sync (all its
//! rounds), signing in, signing out and deleting the account each hold
//! [`SyncLock`] from start to end, so none of them sees another halfway: two
//! rounds can't share a batch, nor can a sign-in land between a request and
//! what its answer does.
//!
//! The lock is an advisory lock on `<database>.sync-lock`, next to the
//! database. The system lets go of it when the holder exits, crashes
//! included. A database in memory can't be shared, so it has none.
//!
//! The lock isn't reentrant: whatever holds it must not ask for it again.

use std::fs::{File, OpenOptions, TryLockError};
use std::path::PathBuf;
use std::thread;
use std::time::{Duration, Instant};

use super::{Db, Error};

/// How long to wait for another process's operation before giving up with
/// [`Error::Busy`]. A sync usually takes a second or two.
const WAIT: Duration = if cfg!(test) {
    Duration::from_millis(200)
} else {
    Duration::from_secs(15)
};
const POLL: Duration = Duration::from_millis(50);

/// Held until dropped.
#[must_use = "the lock is let go of when this is dropped"]
pub struct SyncLock {
    _file: Option<File>,
}

/// Take the lock for `db`, waiting a while if another process has it.
pub fn lock(db: &impl Db) -> Result<SyncLock, Error> {
    let Some(path) = db.with(|conn| {
        conn.path()
            .filter(|p| !p.is_empty())
            .map(|p| PathBuf::from(format!("{p}.sync-lock")))
    }) else {
        return Ok(SyncLock { _file: None });
    };
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&path)
        .map_err(Error::Lock)?;
    let deadline = Instant::now() + WAIT;
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(SyncLock { _file: Some(file) }),
            Err(TryLockError::WouldBlock) if Instant::now() < deadline => thread::sleep(POLL),
            Err(TryLockError::WouldBlock) => return Err(Error::Busy),
            Err(TryLockError::Error(e)) => return Err(Error::Lock(e)),
        }
    }
}
