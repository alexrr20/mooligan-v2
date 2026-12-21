//! Blocking access to the user's data (decks and collection), shared by the
//! views, plus a revision counter that tells views when that data changed.
//!
//! Like [`crate::catalog`]: every method does SQLite work and must run off
//! the UI thread (inside `cx.background_spawn`, see [`run`]). The connection
//! is the user database with the catalog attached read-only
//! ([`db::open_user`]), behind a mutex, and every core call is guarded so a
//! panic becomes an error message.

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use gpui_kit::{App, AppContext as _, Context, Entity, Global, Task, Window};
use mooligan_core::collection::{
    self, CollectionEntry, CollectionPage, ImportMode, ListOptions, Slot, Stats,
};
use mooligan_core::db;
use mooligan_core::decklist::{Exported, ImportReport, Style};
use mooligan_core::decks::{self, Deck, DeckList, DeckSummary, DeckUpdate};
use mooligan_core::friends::{self, Owner, Snapshot};
use mooligan_core::legality::Issue;
use mooligan_core::model::Board;
use mooligan_core::sync::Db;
use rusqlite::Connection;

use crate::catalog::guard;

#[derive(Clone)]
pub struct UserData {
    conn: Arc<Mutex<Connection>>,
}

/// Everything the deck editor shows about one deck.
pub struct DeckPage {
    pub list: DeckList,
    /// Empty when the deck is legal or has no format.
    pub issues: Vec<Issue>,
    /// Copies owned per Oracle id (any printing).
    pub owned: HashMap<String, u32>,
}

/// One page of the collection plus its totals.
pub struct CollectionView {
    pub page: CollectionPage,
    pub stats: Stats,
}

type Result<T> = std::result::Result<T, String>;

/// Run a core call under the lock, turning errors and panics into a message.
macro_rules! call {
    ($self:ident, |$conn:ident| $body:expr) => {{
        let $conn = $self.lock();
        let $conn: &Connection = &$conn;
        guard(|| $body).map_err(|e| worded(e.to_string()))
    }};
}

/// A deck that's open in a view or a dialog can be deleted on another device.
fn worded(error: String) -> String {
    if error.starts_with("deck not found") {
        "This deck was deleted.".into()
    } else {
        error
    }
}

impl UserData {
    /// Open (creating if needed) the user database at `path`, attaching the
    /// catalog at `catalog`.
    pub fn open(path: &Path, catalog: &Path) -> Result<Self> {
        if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty())
            && let Err(e) = std::fs::create_dir_all(dir)
        {
            return Err(format!("can't create {}: {e}", dir.display()));
        }
        let conn = db::open_user(path, catalog).map_err(|e| e.to_string())?;
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
        })
    }

    /// A user database in memory, for tests.
    #[cfg(test)]
    pub fn from_connection(conn: Connection) -> Self {
        Self {
            conn: Arc::new(Mutex::new(conn)),
        }
    }

    fn lock(&self) -> MutexGuard<'_, Connection> {
        self.conn.lock().unwrap_or_else(PoisonError::into_inner)
    }

    // Decks.

    pub fn list_decks(&self) -> Result<Vec<DeckSummary>> {
        call!(self, |c| decks::list_decks(c))
    }

    pub fn create_deck(&self, name: &str, format: Option<&str>) -> Result<Deck> {
        call!(self, |c| decks::create_deck(c, name, format))
    }

    pub fn rename_deck(&self, id: &str, name: &str) -> Result<Deck> {
        let update = DeckUpdate {
            name: Some(name.to_string()),
            ..Default::default()
        };
        call!(self, |c| decks::update_deck(c, id, &update))
    }

    pub fn set_deck_format(&self, id: &str, format: Option<&str>) -> Result<Deck> {
        let update = DeckUpdate {
            format: Some(format.map(str::to_string)),
            ..Default::default()
        };
        call!(self, |c| decks::update_deck(c, id, &update))
    }

    pub fn duplicate_deck(&self, id: &str, name: &str) -> Result<Deck> {
        call!(self, |c| decks::duplicate_deck(c, id, name))
    }

    pub fn delete_deck(&self, id: &str) -> Result<()> {
        call!(self, |c| decks::delete_deck(c, id))
    }

    /// The deck with its legality issues and owned counts, or `None` if it
    /// was deleted.
    pub fn deck_page(&self, id: &str) -> Result<Option<DeckPage>> {
        call!(self, |c| {
            let Some(list) = decks::deck(c, id)? else {
                return Ok(None);
            };
            let issues = decks::check_legality(c, id)?;
            let owned = decks::owned_counts(c, id)?;
            Ok::<_, decks::Error>(Some(DeckPage {
                list,
                issues,
                owned,
            }))
        })
    }

    pub fn deck(&self, id: &str) -> Result<Option<DeckList>> {
        call!(self, |c| decks::deck(c, id))
    }

    pub fn add_to_deck(&self, deck: &str, board: Board, card_id: &str, delta: i32) -> Result<u32> {
        call!(self, |c| decks::add_card(c, deck, board, card_id, delta))
    }

    pub fn set_deck_quantity(
        &self,
        deck: &str,
        board: Board,
        card_id: &str,
        quantity: u32,
    ) -> Result<()> {
        call!(self, |c| decks::set_quantity(
            c, deck, board, card_id, quantity
        ))
    }

    pub fn move_card(
        &self,
        deck: &str,
        card_id: &str,
        from: Board,
        to: Board,
        quantity: u32,
    ) -> Result<()> {
        call!(self, |c| decks::move_card(
            c, deck, card_id, from, to, quantity
        ))
    }

    pub fn set_printing(
        &self,
        deck: &str,
        board: Board,
        card_id: &str,
        new_card_id: &str,
    ) -> Result<()> {
        call!(self, |c| decks::set_printing(
            c,
            deck,
            board,
            card_id,
            new_card_id
        ))
    }

    pub fn import_deck(
        &self,
        name: Option<&str>,
        text: &str,
        format: Option<&str>,
    ) -> Result<(Deck, ImportReport)> {
        call!(self, |c| decks::import_text(c, name, text, format))
    }

    pub fn replace_deck(&self, id: &str, text: &str) -> Result<ImportReport> {
        call!(self, |c| decks::replace_from_text(c, id, text))
    }

    pub fn export_deck(&self, id: &str, style: Style) -> Result<Exported> {
        call!(self, |c| decks::export_text(c, id, style))
    }

    // Collection.

    pub fn collection(&self, opts: &ListOptions) -> Result<CollectionView> {
        call!(self, |c| {
            let page = collection::list(c, opts)?;
            let stats = collection::stats(c)?;
            Ok::<_, collection::Error>(CollectionView { page, stats })
        })
    }

    pub fn collection_add(&self, slot: &Slot, delta: i32) -> Result<u32> {
        call!(self, |c| collection::add(c, slot, delta))
    }

    pub fn collection_entries(&self, oracle_id: &str) -> Result<Vec<CollectionEntry>> {
        call!(self, |c| collection::entries_for_card(c, oracle_id))
    }

    pub fn import_collection(&self, text: &str, mode: ImportMode) -> Result<ImportReport> {
        call!(self, |c| collection::import_text(c, text, mode))
    }

    pub fn export_collection(&self, style: Style) -> Result<Exported> {
        call!(self, |c| collection::export_text(c, style))
    }

    // Friends (local copies of what the server last said).

    pub fn friends_snapshot(&self) -> Result<Option<Snapshot>> {
        call!(self, |c| friends::snapshot(c))
    }

    /// A page of a friend's collection plus its totals, like
    /// [`Self::collection`].
    pub fn friend_collection(&self, friend_id: &str, opts: &ListOptions) -> Result<CollectionView> {
        call!(self, |c| {
            let page = friends::collection(c, friend_id, opts)?;
            let stats = friends::collection_stats(c, friend_id)?;
            Ok::<_, collection::Error>(CollectionView { page, stats })
        })
    }

    /// Friends whose collection has the Oracle card `oracle_id`.
    pub fn friend_owners(&self, oracle_id: &str) -> Result<Vec<Owner>> {
        call!(self, |c| friends::owners(c, oracle_id))
    }
}

/// For syncing, which takes the lock only while it isn't waiting for the
/// network.
impl Db for UserData {
    fn with<R>(&self, f: impl FnOnce(&Connection) -> R) -> R {
        f(&self.lock())
    }
}

/// Counters bumped after every write, so views showing that data reload.
#[derive(Default, Clone, Copy, PartialEq, Eq)]
pub struct Revision {
    pub decks: u64,
    pub collection: u64,
}

struct GlobalRevision(Entity<Revision>);

impl Global for GlobalRevision {}

pub fn init(cx: &mut App) {
    let revision = cx.new(|_| Revision::default());
    cx.set_global(GlobalRevision(revision));
}

impl Revision {
    pub fn global(cx: &App) -> Entity<Revision> {
        cx.global::<GlobalRevision>().0.clone()
    }

    pub fn current(cx: &App) -> Revision {
        *Self::global(cx).read(cx)
    }

    pub fn decks_changed(cx: &mut App) {
        Self::global(cx).update(cx, |r, cx| {
            r.decks += 1;
            cx.notify();
        });
    }

    pub fn collection_changed(cx: &mut App) {
        Self::global(cx).update(cx, |r, cx| {
            r.collection += 1;
            cx.notify();
        });
    }
}

/// Run blocking `work` on a background thread, then `done` with its result
/// on the view (skipped if the view is gone). Dropping the task cancels the
/// `done` step.
pub fn run<V: 'static, T: Send + 'static>(
    cx: &mut Context<V>,
    work: impl FnOnce() -> T + Send + 'static,
    done: impl FnOnce(&mut V, T, &mut Context<V>) + 'static,
) -> Task<()> {
    let task = cx.background_spawn(async move { work() });
    cx.spawn(async move |this, cx| {
        let result = task.await;
        let _ = this.update(cx, |this, cx| done(this, result, cx));
    })
}

/// Like [`run`], with the window (for dialogs and notifications).
pub fn run_in<V: 'static, T: Send + 'static>(
    window: &Window,
    cx: &mut Context<V>,
    work: impl FnOnce() -> T + Send + 'static,
    done: impl FnOnce(&mut V, T, &mut Window, &mut Context<V>) + 'static,
) -> Task<()> {
    let task = cx.background_spawn(async move { work() });
    cx.spawn_in(window, async move |this, cx| {
        let result = task.await;
        let _ = this.update_in(cx, |this, window, cx| done(this, result, window, cx));
    })
}

/// Like [`run_in`], for work that writes: `changed` is told afterwards even
/// if the view is gone by then (its panel or dialog was closed), so the other
/// views reload and the change gets synced.
pub fn write_in<V: 'static, T: Send + 'static>(
    window: &Window,
    cx: &mut Context<V>,
    changed: fn(&mut App),
    work: impl FnOnce() -> T + Send + 'static,
    done: impl FnOnce(&mut V, T, &mut Window, &mut Context<V>) + 'static,
) {
    let task = cx.background_spawn(async move { work() });
    cx.spawn_in(window, async move |this, cx| {
        let result = task.await;
        let _ = cx.update(|_, cx| changed(cx));
        let _ = this.update_in(cx, |this, window, cx| done(this, result, window, cx));
    })
    .detach();
}
