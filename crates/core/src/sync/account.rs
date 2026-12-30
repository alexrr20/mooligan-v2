//! Which account this database is linked to.
//!
//! Signing in is: [`super::client::Client::verify_code`] for a token and the
//! account, [`needs_choice`] to see whether the user must decide what happens
//! to two collections, then [`link`]. Signing out is [`unlink`], which keeps
//! the user's data but not friends' (see [`crate::friends`]).

use std::path::PathBuf;

use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use scrollrack_protocol::Account;

use super::Error;
use crate::{friends, ids};

/// The link between this database and an account.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Link {
    pub account_id: String,
    pub email: String,
    pub server_url: String,
    /// The token's name in the [`super::token::TokenStore`].
    pub token_key: String,
    /// Unix ms; `None` until the first sync finishes.
    pub last_synced_at: Option<i64>,
}

impl Link {
    /// This sign-in, to bind an operation to.
    pub fn identity(&self) -> Identity {
        Identity {
            account_id: self.account_id.clone(),
            token_key: self.token_key.clone(),
        }
    }
}

/// One sign-in: the account and the token it was made with. Another process
/// may sign out or into another account while a request is under way, so
/// whatever a request's answer does to the database is checked against the
/// sign-in that made it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Identity {
    pub account_id: String,
    pub token_key: String,
}

/// What to do with this device's collection when the account has one too.
/// Decks and groups are always kept from both sides, though groups of owned
/// cards only keep what's then in the collection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CollectionChoice {
    /// Add the quantities up. Doubles a collection that's on both sides.
    Combine,
    /// Drop this device's and take the account's.
    UseAccount,
}

/// Both this device and the account have a collection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Conflict {
    pub local_copies: u64,
    pub account_copies: u64,
}

/// The signed-in account, if any.
pub fn current(conn: &Connection) -> Result<Option<Link>, Error> {
    Ok(conn
        .query_row(
            "SELECT account_id, email, server_url, token_key, last_synced_at
             FROM sync_state WHERE signed_in",
            [],
            |r| {
                Ok(Link {
                    account_id: r.get(0)?,
                    email: r.get(1)?,
                    server_url: r.get(2)?,
                    token_key: r.get(3)?,
                    last_synced_at: r.get(4)?,
                })
            },
        )
        .optional()?)
}

/// Whether the user must pick a [`CollectionChoice`] before linking to
/// `account`. Not when either side is empty, nor when this database was
/// already synced with it: that resumes where it left off.
pub fn needs_choice(conn: &Connection, account: &Account) -> Result<Option<Conflict>, Error> {
    if resumes(conn, &account.id)? || account.collection_copies == 0 {
        return Ok(None);
    }
    let local_copies: u64 = conn.query_row(
        "SELECT coalesce(sum(quantity), 0) FROM collection_cards WHERE deleted_at IS NULL",
        [],
        |r| r.get(0),
    )?;
    Ok((local_copies > 0).then_some(Conflict {
        local_copies,
        account_copies: account.collection_copies,
    }))
}

/// The base and cursor belong to `account_id` and a sync has finished.
fn resumes(conn: &Connection, account_id: &str) -> rusqlite::Result<bool> {
    conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM sync_state
                        WHERE account_id = ?1 AND last_synced_at IS NOT NULL)",
        [account_id],
        |r| r.get(0),
    )
}

/// Link this database to `account`; the next [`super::sync`] merges the two.
/// Returns the link made, as it was when made: another process may change
/// it right after.
///
/// A database with decks, cards or groups is first copied next to itself
/// (`user-before-sign-in-<time>.sqlite`), unless it resumes; the copy's path
/// is in the result. `choice` only matters if [`needs_choice`] said so.
pub fn link(
    conn: &Connection,
    account: &Account,
    server_url: &str,
    token_key: &str,
    choice: CollectionChoice,
) -> Result<(Link, Option<PathBuf>), Error> {
    // The copy can't be made inside a transaction, so whether to make one is
    // decided before it, and checked again inside: another process may link
    // the database in between.
    let mut backup = None;
    let mut backed_up = false;
    loop {
        if !backed_up && !resumes(conn, &account.id)? {
            backup = back_up(conn)?;
            backed_up = true;
        }
        let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)?;
        if resumes(&tx, &account.id)? {
            tx.execute(
                "UPDATE sync_state SET signed_in = 1, email = ?1, server_url = ?2, token_key = ?3",
                params![account.email, server_url, token_key],
            )?;
        } else if backed_up {
            replace_link(&tx, account, server_url, token_key, choice)?;
        } else {
            // It stopped resuming since; back up first after all.
            continue;
        }
        let link = current(&tx)?.ok_or(Error::SignedOut)?;
        tx.commit()?;
        return Ok((link, backup));
    }
}

/// Forget the account before, friends included, and link `account` from
/// scratch. Decks that were public there start private here: nobody asked for
/// them to be public on this account.
fn replace_link(
    tx: &Transaction,
    account: &Account,
    server_url: &str,
    token_key: &str,
    choice: CollectionChoice,
) -> Result<(), Error> {
    tx.execute_batch(
        "DELETE FROM sync_outbox;
         DELETE FROM sync_decks;
         DELETE FROM sync_deck_cards;
         DELETE FROM sync_collection;
         DELETE FROM sync_groups;
         DELETE FROM sync_group_cards;
         DELETE FROM sync_state;
         UPDATE decks SET public = 0 WHERE public;",
    )?;
    friends::delete_all(tx)?;
    if choice == CollectionChoice::UseAccount {
        tx.execute(
            "UPDATE collection_cards SET deleted_at = ?1, updated_at = max(?1, updated_at + 1)
             WHERE deleted_at IS NULL",
            [ids::now_ms()],
        )?;
    }
    tx.execute(
        "INSERT INTO sync_state (id, account_id, email, server_url, token_key, signed_in)
         VALUES (1, ?1, ?2, ?3, ?4, 1)",
        params![account.id, account.email, server_url, token_key],
    )?;
    Ok(())
}

/// Sign out. Decks, collection and groups stay, and so does what was synced, so
/// signing back into the same account carries on. Friends' data goes: it may
/// only be read while signed in. The caller drops the token.
///
/// Must not be called inside a transaction.
pub fn unlink(conn: &Connection) -> Result<(), Error> {
    let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)?;
    tx.execute("UPDATE sync_state SET signed_in = 0", [])?;
    friends::delete_all(&tx)?;
    tx.commit()?;
    Ok(())
}

/// [`unlink`], but only if `identity` is still the one signed in: in one
/// transaction, so another process can't sign in between the check and the
/// change. Returns whether it signed out.
///
/// Must not be called inside a transaction.
pub fn unlink_if(conn: &Connection, identity: &Identity) -> Result<bool, Error> {
    let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)?;
    let changed = tx.execute(
        "UPDATE sync_state SET signed_in = 0
         WHERE signed_in AND account_id = ?1 AND token_key = ?2",
        params![identity.account_id, identity.token_key],
    )? > 0;
    if changed {
        friends::delete_all(&tx)?;
    }
    tx.commit()?;
    Ok(changed)
}

/// Copy the user database next to itself, if it's a file with anything in it.
fn back_up(conn: &Connection) -> Result<Option<PathBuf>, Error> {
    let Some(path) = conn.path().filter(|p| !p.is_empty()).map(PathBuf::from) else {
        return Ok(None);
    };
    let has_data: bool = conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM decks WHERE deleted_at IS NULL)
             OR EXISTS (SELECT 1 FROM collection_cards WHERE deleted_at IS NULL)
             OR EXISTS (SELECT 1 FROM card_groups WHERE deleted_at IS NULL)",
        [],
        |r| r.get(0),
    )?;
    if !has_data {
        return Ok(None);
    }
    let stem = path
        .file_stem()
        .map_or_else(|| "user".into(), |s| s.to_string_lossy().into_owned());
    let copy = path.with_file_name(format!("{stem}-before-sign-in-{}.sqlite", ids::now_ms()));
    conn.execute("VACUUM main INTO ?1", [copy.to_string_lossy()])
        .map_err(Error::Backup)?;
    Ok(Some(copy))
}
