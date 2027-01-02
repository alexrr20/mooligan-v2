//! Blocking access to the user's data (decks, collection and groups), shared by the
//! views, plus a revision counter that tells views when that data changed.
//!
//! Like [`crate::catalog`]: every method does SQLite work and must run off
//! the UI thread (inside `cx.background_spawn`, see [`run`]). The connection
//! is the user database with the catalog attached read-only
//! ([`db::open_user`]), behind a mutex, and every core call is guarded so a
//! panic becomes an error message.

use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use gpui_kit::{App, AppContext as _, Context, Entity, Global, Subscription, Task, Window};
use rusqlite::Connection;
use scrollrack_core::art::{self, Art};
use scrollrack_core::bracket::{self, Bracket, Estimate};
use scrollrack_core::buildable::{self, Found, Pool, Search, Site, Store};
use scrollrack_core::collection::{
    self, CollectionEntry, CollectionPage, ImportMode, ListOptions, Slot, Stats,
};
use scrollrack_core::combos;
use scrollrack_core::db;
use scrollrack_core::decklist::{Exported, ImportReport, Style};
use scrollrack_core::decks::categories;
use scrollrack_core::decks::price::{self, DeckPrice};
use scrollrack_core::decks::primer::{self, Primer};
use scrollrack_core::decks::shopping::{self, Missing};
use scrollrack_core::decks::tokens::{self, Token};
use scrollrack_core::decks::{self, Deck, DeckCard, DeckList, DeckSummary, DeckUpdate};
use scrollrack_core::friends::{self, Owner, Snapshot};
use scrollrack_core::groups::{self, Added, Group, GroupSummary, ImportFrom, Kind, Memberships};
use scrollrack_core::legality::Issue;
use scrollrack_core::model::{Board, Finish, Marketplace};
use scrollrack_core::settings;
use scrollrack_core::sync::Db;
use scrollrack_core::sync::protocol::PublicDeck;

use crate::buildable_view::Cards;
use crate::catalog::guard;
use crate::categories::Offered;

#[derive(Clone)]
pub struct UserData {
    conn: Arc<Mutex<Connection>>,
    /// Settings to be written, see [`Self::queue_settings`].
    settings: Arc<Mutex<BTreeMap<&'static str, String>>>,
}

/// Everything the deck editor shows about one deck.
pub struct DeckPage {
    pub list: DeckList,
    /// The art behind the header.
    pub banner: Option<Art>,
    /// Empty when the deck is legal or has no format.
    pub issues: Vec<Issue>,
    /// Copies owned per Oracle id (any printing).
    pub owned: HashMap<String, u32>,
    pub price: DeckPrice,
    /// `None` if the catalog doesn't know them.
    pub tokens: Option<Vec<Token>>,
    /// For its cards, each of which has a menu with them.
    pub categories: Arc<Offered>,
    pub primer: Primer,
    /// A primer too long to save, as it was left.
    pub primer_draft: Option<String>,
}

/// See [`UserData::deck_page`].
fn deck_page(
    c: &Connection,
    id: &str,
    market: Marketplace,
) -> std::result::Result<Option<DeckPage>, decks::Error> {
    let Some(list) = decks::deck(c, id)? else {
        return Ok(None);
    };
    let issues = decks::check_legality(c, id)?;
    let owned = decks::owned_counts(c, id)?;
    let price = price::price(c, &list, &owned, market)?;
    let tokens = tokens::tokens(c, id)?;
    let categories = Arc::new(Offered::load(c, id, &list.cards)?);
    let primer = Primer::new(&list.deck.description);
    let primer_draft = settings::get(c, &draft_setting(id))?;
    let banner = decks::banner(c, &list)?;
    Ok(Some(DeckPage {
        list,
        banner,
        issues,
        owned,
        price,
        tokens,
        categories,
        primer,
        primer_draft,
    }))
}

/// See [`UserData::missing_cards`].
fn missing_cards(
    c: &Connection,
    id: &str,
    market: Marketplace,
) -> std::result::Result<Vec<Missing>, decks::Error> {
    let list = decks::deck(c, id)?.ok_or_else(|| decks::Error::NotFound(id.into()))?;
    let owned = decks::owned_counts(c, id)?;
    Ok(shopping::missing(c, &list, &owned, market)?)
}

/// The setting with a deck's [`DeckPage::primer_draft`].
fn draft_setting(deck: &str) -> String {
    format!("primer_draft.{deck}")
}

/// One page of the collection plus its totals.
pub struct CollectionView {
    pub page: CollectionPage,
    pub stats: Stats,
}

/// The groups, and which of them have some piles.
#[derive(Default)]
pub struct Groups {
    pub all: Vec<GroupSummary>,
    /// Copies of the piles in each group.
    pub memberships: Memberships,
    /// Copies of the piles in the collection.
    pub owned: HashMap<Slot, u32>,
}

impl Groups {
    fn load(conn: &Connection, card_ids: &[&str]) -> std::result::Result<Self, groups::Error> {
        Ok(Self {
            all: groups::list(conn)?,
            memberships: groups::memberships(conn, card_ids)?,
            owned: collection::quantities(conn, card_ids)?,
        })
    }

    /// Copies of a pile in a group.
    pub fn copies(&self, group_id: &str, pile: &Slot) -> u32 {
        (self.memberships.get(pile))
            .and_then(|groups| groups.get(group_id))
            .copied()
            .unwrap_or(0)
    }

    pub fn owned(&self, pile: &Slot) -> u32 {
        self.owned.get(pile).copied().unwrap_or(0)
    }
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

/// A deck or a group that's open in a view or a dialog can be deleted on
/// another device.
fn worded(error: String) -> String {
    if error.starts_with("deck not found") {
        "This deck was deleted.".into()
    } else if error.starts_with("group not found") {
        "This group was deleted.".into()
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
            settings: Arc::default(),
        })
    }

    /// A user database in memory, for tests.
    #[cfg(test)]
    pub fn from_connection(conn: Connection) -> Self {
        Self {
            conn: Arc::new(Mutex::new(conn)),
            settings: Arc::default(),
        }
    }

    fn lock(&self) -> MutexGuard<'_, Connection> {
        self.conn.lock().unwrap_or_else(PoisonError::into_inner)
    }

    // Settings, see [`settings`].

    /// What these are at one moment, those not written yet included.
    pub fn settings<const N: usize>(&self, names: [&str; N]) -> Result<[Option<String>; N]> {
        call!(self, |c| {
            let queued = self.queued_settings().clone();
            let mut values = [const { None }; N];
            for (value, name) in values.iter_mut().zip(names) {
                *value = match queued.get(name) {
                    Some(value) => Some(value.clone()),
                    None => settings::get(c, name)?,
                };
            }
            Ok::<_, rusqlite::Error>(values)
        })
    }

    /// Change settings, which [`Self::save_settings`] then writes. Doesn't
    /// wait for the database, so this one can be called on the UI thread: the
    /// order of the calls is the order of the changes, whenever they're saved.
    pub fn queue_settings(&self, values: impl IntoIterator<Item = (&'static str, String)>) {
        self.queued_settings().extend(values);
    }

    /// Write the settings that were queued by now. They stay queued if that
    /// fails.
    pub fn save_settings(&self) -> Result<()> {
        call!(self, |c| {
            // Under the database's lock, so that no older ones come after.
            let queued = std::mem::take(&mut *self.queued_settings());
            let write = || {
                let tx = c.unchecked_transaction()?;
                for (name, value) in &queued {
                    settings::set(&tx, name, value)?;
                }
                tx.commit()
            };
            let written: rusqlite::Result<()> = write();
            if written.is_err() {
                let mut pending = self.queued_settings();
                for (name, value) in queued {
                    // Unless it was changed again meanwhile.
                    pending.entry(name).or_insert(value);
                }
            }
            written
        })
    }

    fn queued_settings(&self) -> MutexGuard<'_, BTreeMap<&'static str, String>> {
        self.settings.lock().unwrap_or_else(PoisonError::into_inner)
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
        call!(self, |c| {
            decks::delete_deck(c, id)?;
            settings::remove(c, &draft_setting(id))?;
            Ok::<_, decks::Error>(())
        })
    }

    /// The deck with its legality issues and owned counts, or `None` if it
    /// was deleted. `market`: whose prices.
    pub fn deck_page(&self, id: &str, market: Marketplace) -> Result<Option<DeckPage>> {
        call!(self, |c| deck_page(c, id, market))
    }

    /// The combos in a deck, by those in the file `store`, and what these are.
    /// `None` until some were downloaded.
    pub fn combos(
        &self,
        store: &Path,
        list: &DeckList,
    ) -> Result<Option<(combos::Found, combos::Info)>> {
        call!(self, |c| {
            let store = combos::Store::open(store)?;
            let Some(info) = store.info()? else {
                return Ok(None);
            };
            Ok::<_, combos::Error>(Some((combos::find(c, &store, list)?, info)))
        })
    }

    /// The bracket a deck is likely in; `None` if they aren't for it. `store` is
    /// as for [`Self::combos`], if there are any.
    pub fn bracket(&self, store: Option<&Path>, list: &DeckList) -> Result<Option<Estimate>> {
        call!(self, |c| {
            // Opening it would make it.
            let store = store.filter(|path| path.exists());
            let store = store.map(combos::Store::open).transpose()?;
            bracket::estimate(c, store.as_ref(), list)
        })
    }

    pub fn deck(&self, id: &str) -> Result<Option<DeckList>> {
        call!(self, |c| decks::deck(c, id))
    }

    pub fn add_to_deck(&self, deck: &str, slot: &decks::Slot, delta: i32) -> Result<u32> {
        call!(self, |c| decks::add_card(c, deck, slot, delta))
    }

    pub fn set_deck_quantity(&self, deck: &str, slot: &decks::Slot, quantity: u32) -> Result<()> {
        call!(self, |c| decks::set_quantity(c, deck, slot, quantity))
    }

    pub fn move_card(
        &self,
        deck: &str,
        slot: &decks::Slot,
        to: Board,
        quantity: u32,
    ) -> Result<()> {
        call!(self, |c| decks::move_card(c, deck, slot, to, quantity))
    }

    /// Turn `quantity` copies in a slot into another finish.
    pub fn set_finish(
        &self,
        deck: &str,
        slot: &decks::Slot,
        finish: Finish,
        quantity: u32,
    ) -> Result<()> {
        call!(self, |c| decks::set_finish(c, deck, slot, finish, quantity))
    }

    pub fn set_printing(&self, deck: &str, slot: &decks::Slot, new_card_id: &str) -> Result<()> {
        call!(self, |c| decks::set_printing(c, deck, slot, new_card_id))
    }

    /// Swap every card for its cheapest printing. Returns how many copies
    /// changed.
    pub fn use_cheapest_printings(&self, deck: &str, market: Marketplace) -> Result<u32> {
        call!(self, |c| decks::use_cheapest_printings(c, deck, market))
    }

    /// The categories to offer for the cards of a deck that has `cards`.
    pub fn offered_categories(&self, deck: &str, cards: &[DeckCard]) -> Result<Offered> {
        call!(self, |c| Offered::load(c, deck, cards))
    }

    /// Give a card of a deck these categories, besides those it has.
    pub fn add_categories(&self, deck: &str, oracle_id: &str, names: &[String]) -> Result<()> {
        call!(self, |c| categories::add(c, deck, oracle_id, names)
            .map(drop))
    }

    pub fn remove_category(&self, deck: &str, oracle_id: &str, name: &str) -> Result<()> {
        let name = [name.to_string()];
        call!(self, |c| categories::remove(c, deck, oracle_id, &name)
            .map(drop))
    }

    /// Call a deck's category something else, or make it part of the one that's
    /// called that.
    pub fn rename_category(&self, deck: &str, from: &str, to: &str) -> Result<()> {
        call!(self, |c| categories::rename(c, deck, from, to))
    }

    /// Take a category from every card of a deck.
    pub fn delete_category(&self, deck: &str, name: &str) -> Result<()> {
        call!(self, |c| categories::delete(c, deck, name))
    }

    /// Save the primer, instead of any draft of it.
    pub fn set_primer(&self, deck: &str, text: &str) -> Result<()> {
        let update = DeckUpdate {
            description: Some(text.to_string()),
            ..Default::default()
        };
        call!(self, |c| {
            decks::update_deck(c, deck, &update)?;
            settings::remove(c, &draft_setting(deck))?;
            Ok::<_, decks::Error>(())
        })
    }

    /// Keep a primer that can't be saved, on this device, or forget it.
    pub fn set_primer_draft(&self, deck: &str, text: Option<&str>) -> Result<()> {
        let name = draft_setting(deck);
        call!(self, |c| match text {
            Some(text) => settings::set(c, &name, text),
            None => settings::remove(c, &name),
        })
    }

    /// Use the art of `card_id` as the deck's banner, or the usual again.
    pub fn set_deck_banner(&self, deck: &str, card_id: Option<String>) -> Result<()> {
        let update = DeckUpdate {
            banner_card_id: Some(card_id),
            ..Default::default()
        };
        call!(self, |c| decks::update_deck(c, deck, &update).map(drop))
    }

    /// Change what part of the banner shows, or go back to the usual.
    pub fn set_banner_position(&self, deck: &str, position: Option<i64>) -> Result<()> {
        let update = DeckUpdate {
            banner_position: Some(position),
            ..Default::default()
        };
        call!(self, |c| decks::update_deck(c, deck, &update).map(drop))
    }

    /// The printing to show for a card named in the primer of a deck with
    /// these cards; see [`primer::find_card`].
    pub fn primer_card(&self, cards: &[DeckCard], name: &str) -> Result<Option<String>> {
        call!(self, |c| primer::find_card(c, cards, name))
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

    /// `finishes`: with the foil and etched cards marked.
    pub fn export_deck(&self, id: &str, style: Style, finishes: bool) -> Result<Exported> {
        call!(self, |c| decks::export_text(c, id, style, finishes))
    }

    /// The copies of a deck's cards that aren't in the collection. `market`:
    /// whose prices.
    pub fn missing_cards(&self, id: &str, market: Marketplace) -> Result<Vec<Missing>> {
        call!(self, |c| missing_cards(c, id, market))
    }

    /// Say which bracket the deck is; `None` goes back to the estimate.
    pub fn set_deck_bracket(&self, id: &str, bracket: Option<Bracket>) -> Result<()> {
        let update = DeckUpdate {
            bracket: Some(bracket),
            ..Default::default()
        };
        call!(self, |c| decks::update_deck(c, id, &update).map(drop))
    }

    /// Let everyone with an account see the deck, or only the user.
    pub fn set_deck_public(&self, id: &str, public: bool) -> Result<()> {
        let update = DeckUpdate {
            public: Some(public),
            ..Default::default()
        };
        call!(self, |c| decks::update_deck(c, id, &update).map(drop))
    }

    // Other people's public decks, as the server sent them.

    /// One, shown as if it were the user's, without making it one.
    pub fn preview_public(&self, deck: &PublicDeck, market: Marketplace) -> Result<DeckPage> {
        call!(self, |c| {
            decks::preview_public(c, deck, |c, id| {
                deck_page(c, id, market)?.ok_or_else(|| decks::Error::NotFound(id.into()))
            })
        })
    }

    /// The copies of its cards that aren't in the collection.
    pub fn missing_from_public(
        &self,
        deck: &PublicDeck,
        market: Marketplace,
    ) -> Result<Vec<Missing>> {
        call!(self, |c| {
            decks::preview_public(c, deck, |c, id| missing_cards(c, id, market))
        })
    }

    /// Make a copy of it one of the user's decks.
    pub fn save_public(&self, deck: &PublicDeck) -> Result<Deck> {
        call!(self, |c| decks::copy_public(c, deck))
    }

    // Decks to build, see [`buildable`].

    /// What there is to build with: the group `group`, or the collection.
    /// `None` if the group was deleted.
    pub fn cards_to_build_with(&self, group: Option<&str>) -> Result<Option<Cards>> {
        call!(self, |c| {
            let pool = match Pool::load(c, group) {
                Err(buildable::Error::Group(groups::Error::NotFound(_))) => return Ok(None),
                pool => pool?,
            };
            Ok::<_, buildable::Error>(Some(Cards {
                groups: groups::list(c)?,
                commanders: buildable::commanders(c, &pool)?,
                empty: pool.is_empty(),
            }))
        })
    }

    /// The decks found so far, see [`buildable::matches`]. `store` is the file they're in.
    pub fn buildable_decks(
        &self,
        store: &Path,
        group: Option<&str>,
        market: Marketplace,
    ) -> Result<Found> {
        call!(self, |c| {
            let pool = Pool::load(c, group)?;
            buildable::matches(c, &Store::open(store)?, &pool, market)
        })
    }

    /// The copies of one of those decks that aren't in the collection.
    pub fn missing_to_build(
        &self,
        store: &Path,
        id: i64,
        group: Option<&str>,
        market: Marketplace,
    ) -> Result<Vec<Missing>> {
        call!(self, |c| {
            let pool = Pool::load(c, group)?;
            buildable::missing(c, &Store::open(store)?, &pool, id, market)
        })
    }

    /// Make one of those decks the user's.
    pub fn save_buildable(&self, store: &Path, id: i64, name: &str) -> Result<Deck> {
        let text = guard(|| {
            Store::open(store)?
                .text(id)?
                .ok_or(buildable::Error::NoDeck)
        })
        .map_err(|e| e.to_string())?;
        let (deck, _) = self.import_deck(Some(name), &text, Some(buildable::FORMAT))?;
        Ok(deck)
    }

    /// One of those decks, shown as if it were the user's, without making it
    /// one.
    pub fn preview_buildable(
        &self,
        store: &Path,
        id: i64,
        name: &str,
        market: Marketplace,
    ) -> Result<DeckPage> {
        let text = guard(|| {
            Store::open(store)?
                .text(id)?
                .ok_or(buildable::Error::NoDeck)
        })
        .map_err(|e| e.to_string())?;
        let format = Some(buildable::FORMAT);
        call!(self, |c| {
            decks::preview(c, Some(name), &text, format, |c, id| {
                deck_page(c, id, market)?.ok_or_else(|| decks::Error::NotFound(id.into()))
            })
        })
    }

    /// Get ready to look for more of those decks: led by `commander`, or by any.
    pub fn search_decks<S: Site>(
        &self,
        site: S,
        store: &Path,
        group: Option<&str>,
        commander: Option<&str>,
    ) -> Result<Search<S>> {
        call!(self, |c| {
            let (pool, store) = (Pool::load(c, group)?, Store::open(store)?);
            match commander {
                Some(name) => Search::led_by(site, store, c, pool, name),
                None => Search::new(site, store, c, pool),
            }
        })
    }

    /// The next request of a search for decks, see [`Search::step`]. Waits for
    /// it without keeping the database.
    pub fn search_step<S: Site>(&self, search: &mut Search<S>) -> Result<bool> {
        guard(|| search.step(self)).map_err(|e| e.to_string())
    }

    // Collection.

    /// A page of the group `id` (of the whole collection without one) plus
    /// its totals, and the groups of its piles. The group is `None` if it was
    /// deleted: the page is the collection's then.
    pub fn collection(
        &self,
        id: Option<&str>,
        opts: &ListOptions,
    ) -> Result<(Option<Group>, CollectionView, Groups)> {
        call!(self, |c| {
            let group = match id {
                Some(id) => groups::group(c, id)?,
                None => None,
            };
            let (page, stats) = match &group {
                Some(group) => (
                    groups::cards(c, &group.id, opts)?,
                    groups::stats(c, &group.id)?,
                ),
                None => (collection::list(c, opts)?, collection::stats(c)?),
            };
            let ids: Vec<&str> = page.entries.iter().map(|e| e.card_id.as_str()).collect();
            let groups = Groups::load(c, &ids)?;
            Ok::<_, groups::Error>((group, CollectionView { page, stats }, groups))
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

    // Groups.

    /// The groups, with where the piles of these printings are.
    pub fn groups(&self, card_ids: &[&str]) -> Result<Groups> {
        call!(self, |c| Groups::load(c, card_ids))
    }

    pub fn create_group(&self, name: &str, kind: Kind) -> Result<Group> {
        call!(self, |c| groups::create(c, name, kind))
    }

    /// Create a group with `copies` of a pile in it, or not at all.
    pub fn create_group_with(
        &self,
        name: &str,
        kind: Kind,
        slot: &Slot,
        copies: i32,
    ) -> Result<Group> {
        call!(self, |c| groups::create_with(c, name, kind, slot, copies))
    }

    /// Create a group with what [`Self::group_add_matching`] adds, or not at
    /// all.
    pub fn create_group_with_matching(
        &self,
        name: &str,
        kind: Kind,
        from: Option<&str>,
        query: &str,
    ) -> Result<(Group, Added)> {
        call!(self, |c| groups::create_with_matching(
            c, name, kind, from, query
        ))
    }

    pub fn rename_group(&self, id: &str, name: &str) -> Result<()> {
        call!(self, |c| groups::rename(c, id, name))
    }

    pub fn delete_group(&self, id: &str) -> Result<()> {
        call!(self, |c| groups::delete(c, id))
    }

    pub fn group_add(&self, id: &str, slot: &Slot, delta: i32) -> Result<u32> {
        call!(self, |c| groups::add(c, id, slot, delta))
    }

    pub fn import_group(&self, id: &str, text: &str, from: ImportFrom) -> Result<ImportReport> {
        call!(self, |c| groups::import_text(c, id, text, from))
    }

    /// Add what matches `query` in the collection, or in the group `from`.
    pub fn group_add_matching(&self, id: &str, from: Option<&str>, query: &str) -> Result<Added> {
        call!(self, |c| groups::add_matching(c, id, from, query))
    }

    pub fn export_group(&self, id: &str, style: Style) -> Result<Exported> {
        call!(self, |c| groups::export_text(c, id, style))
    }

    // Card art, for the profile's pictures.

    /// `None` if the catalog doesn't have it.
    pub fn art(&self, card_id: &str) -> Result<Option<Art>> {
        call!(self, |c| art::get(c, card_id))
    }

    /// The art of each of those the catalog has, by id.
    pub fn arts(&self, card_ids: &[String]) -> Result<HashMap<String, Art>> {
        call!(self, |c| {
            let mut arts = HashMap::new();
            for id in card_ids {
                if let Some(art) = art::get(c, id)? {
                    arts.insert(id.clone(), art);
                }
            }
            Ok::<_, rusqlite::Error>(arts)
        })
    }

    /// Art to pick from, see [`art::find`].
    pub fn find_art(&self, query: &str, deck: Option<&str>, limit: usize) -> Result<Vec<Art>> {
        call!(self, |c| art::find(c, query, deck, limit))
    }

    // Friends (local copies of what the server last said).

    pub fn friends_snapshot(&self) -> Result<Option<Snapshot>> {
        call!(self, |c| friends::snapshot(c))
    }

    /// A page of a friend's collection, or of their group `group_id`, like
    /// [`Self::collection`]. Of the [`Groups`], only which there are.
    pub fn friend_collection(
        &self,
        friend_id: &str,
        group_id: Option<&str>,
        opts: &ListOptions,
    ) -> Result<(Option<Group>, CollectionView, Groups)> {
        call!(self, |c| {
            let all = friends::groups(c, friend_id)?;
            let group = (all.iter().map(|g| &g.group))
                .find(|g| Some(g.id.as_str()) == group_id)
                .cloned();
            let (page, stats) = match &group {
                Some(group) => (
                    friends::group_cards(c, friend_id, &group.id, opts)?,
                    friends::group_stats(c, friend_id, &group.id)?,
                ),
                None => (
                    friends::collection(c, friend_id, opts)?,
                    friends::collection_stats(c, friend_id)?,
                ),
            };
            let groups = Groups {
                all,
                ..Groups::default()
            };
            Ok::<_, collection::Error>((group, CollectionView { page, stats }, groups))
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

/// Counters bumped after every write, so views showing that data reload. Most
/// show cards along with it, so they go by all of them.
#[derive(Default, Clone, Copy, PartialEq, Eq)]
pub struct Revision {
    pub decks: u64,
    /// The collection and its groups, which change with it.
    pub collection: u64,
    /// The card catalog, which isn't the user's: nothing to sync.
    pub catalog: u64,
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

    pub fn catalog_changed(cx: &mut App) {
        Self::global(cx).update(cx, |r, cx| {
            r.catalog += 1;
            cx.notify();
        });
    }

    /// Run `changed` on the view whenever there's another catalog.
    pub fn on_catalog<V: 'static>(
        cx: &mut Context<V>,
        changed: impl Fn(&mut V, &mut Context<V>) + 'static,
    ) -> Subscription {
        let mut last = Self::current(cx).catalog;
        cx.observe(&Self::global(cx), move |this, revision, cx| {
            let now = revision.read(cx).catalog;
            if now != last {
                last = now;
                changed(this, cx);
            }
        })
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
