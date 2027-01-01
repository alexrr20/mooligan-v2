//! Sync of decks, the collection and its groups with the user's account.
//!
//! Signing in is optional; nothing here runs or touches the network until
//! the user does. See docs/ARCHITECTURE.md for the design and
//! [`scrollrack_protocol`] for the messages.
//!
//! - [`engine`]: what to send, and merging what comes back. No network.
//! - [`account`]: which account this database belongs to.
//! - [`client`]: the server over HTTP.
//! - [`token`]: where the sign-in token is kept.
//! - [`lock`]: one sync, sign-in or sign-out at a time per database, across
//!   processes.
//!
//! [`sync`] does a full round. It takes the database through [`Db`] so it can
//! let go of it while waiting for the network.

pub mod account;
pub mod client;
pub mod engine;
pub mod lock;
#[cfg(any(test, feature = "sync-testkit"))]
pub mod testkit;
#[cfg(test)]
mod tests;
pub mod token;

use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};

use rusqlite::Connection;
use scrollrack_protocol::{ErrorCode, SyncRequest, SyncResponse, VerifyResponse};

use account::Link;

use crate::backup;

pub use account::{CollectionChoice, Identity};
pub use client::{ApiError, Client};
pub use lock::{SyncLock, lock};
pub use scrollrack_protocol as protocol;
pub use token::TokenStore;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("database error: {0}")]
    Db(#[from] rusqlite::Error),
    #[error(transparent)]
    Api(#[from] ApiError),
    #[error(transparent)]
    Token(#[from] token::Error),
    #[error("not signed in")]
    SignedOut,
    /// Another process signed in again (perhaps to another account) while
    /// this was talking to the server for the sign-in before.
    #[error("signed in again elsewhere meanwhile")]
    AccountChanged,
    /// Another process kept the database's [`lock`], or it kept changing
    /// hands.
    #[error("another sync is running")]
    Busy,
    #[error("couldn't lock the database for syncing: {0}")]
    Lock(std::io::Error),
    #[error("couldn't back up your data before signing in: {0}")]
    Backup(#[from] backup::Error),
    #[error("the saved sync state is damaged: {0}")]
    Damaged(String),
}

/// The server, as [`sync`] needs it.
pub trait Transport {
    fn sync(&self, request: &SyncRequest) -> Result<SyncResponse, ApiError>;
}

/// Short-lived access to the user database.
pub trait Db {
    fn with<R>(&self, f: impl FnOnce(&Connection) -> R) -> R;
}

impl Db for Connection {
    fn with<R>(&self, f: impl FnOnce(&Connection) -> R) -> R {
        f(self)
    }
}

impl Db for Mutex<Connection> {
    fn with<R>(&self, f: impl FnOnce(&Connection) -> R) -> R {
        f(&self.lock().unwrap_or_else(PoisonError::into_inner))
    }
}

impl<T: Transport + ?Sized> Transport for &T {
    fn sync(&self, request: &SyncRequest) -> Result<SyncResponse, ApiError> {
        (**self).sync(request)
    }
}

impl<T: Db> Db for Arc<T> {
    fn with<R>(&self, f: impl FnOnce(&Connection) -> R) -> R {
        (**self).with(f)
    }
}

/// What a [`sync`] changed locally, so views know what to reload.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Outcome {
    pub decks_changed: bool,
    /// The collection or its groups.
    pub collection_changed: bool,
    /// Changes sent.
    pub sent: usize,
    /// Rows received, our own coming back included.
    pub received: usize,
}

/// Times a round may find that another process got there first.
pub(crate) const MAX_CONFLICTS: usize = 5;

/// Send every local change and merge everything new, for whoever is signed
/// in now; `server` must have their token. See [`sync_as`].
pub fn sync(db: &impl Db, server: &impl Transport) -> Result<Outcome, Error> {
    let link = db.with(account::current)?.ok_or(Error::SignedOut)?;
    let mut outcome = Outcome::default();
    sync_as(db, server, &link.identity(), &mut outcome)?;
    Ok(outcome)
}

/// Send every local change and merge everything new, for the sign-in
/// `identity`, whose token `server` sends. What was merged is added to
/// `outcome`, also when this fails halfway.
///
/// Edits made while this runs are kept; they're sent by the next round,
/// which this starts itself when there's more to send. On an error,
/// whatever was already merged stays, and the next call picks up from there.
///
/// Holds the database's [`lock`] throughout, so no other sync, sign-in or
/// sign-out runs meanwhile. Should another process still sign out or in
/// again (one that doesn't take the lock), this stops with
/// [`Error::SignedOut`] or [`Error::AccountChanged`]: `server` answers for
/// `identity` only, so nothing more of it may be merged nor anything sent.
///
/// Must not be called while the connection is inside a transaction, nor with
/// `db` locked by this thread, nor with the [`lock`] held.
pub fn sync_as(
    db: &impl Db,
    server: &impl Transport,
    identity: &Identity,
    outcome: &mut Outcome,
) -> Result<(), Error> {
    let _lock = lock(db)?;
    rounds(db, server, identity, outcome)
}

/// [`sync_as`], with the lock already held.
fn rounds(
    db: &impl Db,
    server: &impl Transport,
    identity: &Identity,
    outcome: &mut Outcome,
) -> Result<(), Error> {
    let mut conflicts = 0;
    let mut resynced = false;
    // The first round always asks for news; later ones only run while there
    // are changes to send.
    let mut first = true;
    loop {
        let round = db.with(|conn| engine::begin(conn, identity))?;
        if !first && round.batch.is_none() {
            return Ok(());
        }
        let answer = server.sync(&SyncRequest {
            cursor: round.cursor,
            batch: round.batch.clone(),
            epoch: round.epoch.clone(),
        });
        let merged = match answer {
            Err(e) if e.code() == Some(ErrorCode::AccountFull) => {
                // Refused as a whole, so nothing of it was applied. Let it
                // go: kept, it would be sent again and again, and removals
                // made to get under the limit would wait behind it.
                db.with(|conn| engine::drop_batch(conn, &round))?;
                return Err(e.into());
            }
            Err(e) if e.code() == Some(ErrorCode::Resync) && !resynced => {
                resynced = true;
                let from_start = server.sync(&SyncRequest {
                    cursor: 0,
                    batch: None,
                    epoch: None,
                })?;
                let pages = all_pages(server, from_start)?;
                db.with(|conn| engine::reconcile(conn, &round, &pages))?
                    .map(|merged| (merged, 0))
            }
            answer => {
                let pages = all_pages(server, answer?)?;
                db.with(|conn| engine::finish(conn, &round, &pages))?
                    .map(|merged| {
                        let sent = round.batch.as_ref().map_or(0, |b| b.changes.len());
                        (merged, sent)
                    })
            }
        };
        match merged {
            Some((merged, sent)) => {
                outcome.decks_changed |= merged.decks_changed;
                outcome.collection_changed |= merged.collection_changed;
                outcome.received += merged.received;
                outcome.sent += sent;
                first = false;
            }
            None => {
                conflicts += 1;
                if conflicts > MAX_CONFLICTS {
                    return Err(Error::Busy);
                }
            }
        }
    }
}

/// `first` and the pages after it.
fn all_pages(server: &impl Transport, first: SyncResponse) -> Result<Vec<SyncResponse>, Error> {
    let mut pages = vec![first];
    while let Some(last) = pages.last().filter(|p| p.more) {
        let cursor = last.cursor;
        let page = server.sync(&SyncRequest {
            cursor,
            batch: None,
            epoch: Some(last.epoch.clone()).filter(|e| !e.is_empty()),
        })?;
        if page.more && page.cursor <= cursor {
            return Err(ApiError::BadResponse("the cursor didn't advance".into()).into());
        }
        pages.push(page);
    }
    Ok(pages)
}

// ---------------------------------------------------------------------------
// Whole operations, for the CLI and the apps

/// The signed-in account's server, or [`Error::SignedOut`].
pub fn connect(db: &impl Db, tokens: &TokenStore) -> Result<Client, Error> {
    Ok(session(db, tokens)?.1)
}

/// The sign-in, and its server with its token.
pub(crate) fn session(db: &impl Db, tokens: &TokenStore) -> Result<(Link, Client), Error> {
    let link = db.with(account::current)?.ok_or(Error::SignedOut)?;
    let client = client_for(&link, tokens)?;
    Ok((link, client))
}

fn client_for(link: &Link, tokens: &TokenStore) -> Result<Client, Error> {
    // The keychain may ask the user first; don't hold the database meanwhile.
    let token = tokens.load(&link.token_key)?.ok_or(Error::SignedOut)?;
    Ok(Client::new(&link.server_url)?.with_token(token))
}

/// [`sync`] with the signed-in account. If the server no longer accepts this
/// device (it was signed out from another one), sign out here too.
pub fn sync_account(db: &impl Db, tokens: &TokenStore) -> Result<Outcome, Error> {
    let (link, client) = session(db, tokens)?;
    sync_signed_in(db, tokens, &link.identity(), &client)
}

/// [`sync_as`], and sign out of `identity` if the server no longer accepts it.
fn sync_signed_in(
    db: &impl Db,
    tokens: &TokenStore,
    identity: &Identity,
    server: &impl Transport,
) -> Result<Outcome, Error> {
    let _lock = lock(db)?;
    let mut outcome = Outcome::default();
    let result = rounds(db, server, identity, &mut outcome);
    if let Err(Error::Api(e)) = &result
        && e.code() == Some(ErrorCode::Unauthorized)
    {
        // That sign-in is over, but another one may have taken its place.
        forget(db, tokens, identity)?;
    }
    result.map(|()| outcome)
}

/// Finish signing in: keep the token and link the database. Returns the link
/// made, whatever another process does next, and the backup's path if one
/// was made (see [`account::link`]).
pub fn sign_in(
    db: &impl Db,
    tokens: &TokenStore,
    client: &Client,
    verified: &VerifyResponse,
    choice: CollectionChoice,
) -> Result<(Link, Option<PathBuf>), Error> {
    let _lock = lock(db)?;
    let key = token::new_key();
    tokens.save(&key, &verified.token)?;
    let linked = db.with(|conn| account::link(conn, &verified.account, client.url(), &key, choice));
    if linked.is_err() {
        // Not in use; a leftover is harmless.
        let _ = tokens.delete(&key);
    }
    linked
}

/// Delete the account `confirmed` (the one the user agreed to delete) on the
/// server, then sign out here. Local decks and collection stay. Nothing is
/// deleted if another sign-in has taken its place meanwhile.
pub fn delete_account(db: &impl Db, tokens: &TokenStore, confirmed: &Link) -> Result<(), Error> {
    let _lock = lock(db)?;
    let (link, client) = session(db, tokens)?;
    if link.identity() != confirmed.identity() {
        return Err(Error::AccountChanged);
    }
    client.delete_account()?;
    forget(db, tokens, &link.identity())
}

/// Everything the server keeps for the signed-in account.
pub fn export_account(db: &impl Db, tokens: &TokenStore) -> Result<protocol::Export, Error> {
    Ok(connect(db, tokens)?.export()?)
}

/// Sign this device out. Works offline: the server then just doesn't hear of
/// it, but the token is gone from here.
pub fn sign_out(db: &impl Db, tokens: &TokenStore) -> Result<(), Error> {
    let _lock = lock(db)?;
    let Some(link) = db.with(account::current)? else {
        return Ok(());
    };
    if let Ok(client) = client_for(&link, tokens) {
        let _ = client.logout();
    }
    forget(db, tokens, &link.identity())
}

/// Sign out of `identity` here, unless another sign-in has taken its place
/// meanwhile, and drop its token: it's of no use any more either way. With
/// the [`lock`] held.
pub(crate) fn forget(db: &impl Db, tokens: &TokenStore, identity: &Identity) -> Result<(), Error> {
    db.with(|conn| account::unlink_if(conn, identity))?;
    tokens.delete(&identity.token_key)?;
    Ok(())
}
