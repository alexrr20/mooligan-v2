//! An in-memory server, and randomized checks that devices end up the same.
//! The real server's tests run the checks too (feature `sync-testkit`).

use std::collections::{BTreeMap, HashSet};
use std::sync::Mutex;

use rusqlite::{Connection, params};
use scrollrack_protocol::{
    Changes, CollectionRow, DeckCardRow, DeckCategoriesRow, DeckRow, ErrorBody, ErrorCode,
    GroupCardRow, GroupRow, MAX_PAGE_ROWS, MAX_QUANTITY, SyncRequest, SyncResponse,
};

use super::account::{self, CollectionChoice};
use super::{ApiError, Transport, engine, sync};
use crate::bracket::Bracket;
use crate::collection::{self, ImportMode, Slot};
use crate::decks::{self, DeckUpdate, categories};
use crate::groups::{self, ImportFrom, Kind};
use crate::model::{Board, Condition, Finish, text};
use crate::{db, ids};

/// Splitmix64: small, seedable, good enough here.
pub struct Rng(pub u64);

impl Rng {
    pub fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    pub fn below(&mut self, n: usize) -> usize {
        (self.next_u64() % n as u64) as usize
    }

    fn chance(&mut self, percent: usize) -> bool {
        self.below(100) < percent
    }

    fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        &items[self.below(items.len())]
    }
}

/// One account's server, following the rules in [`scrollrack_protocol`].
pub struct MemoryServer {
    state: Mutex<State>,
    page_rows: usize,
    /// Most collection entries with cards in them; see
    /// [`ErrorCode::AccountFull`].
    max_collection: usize,
}

#[derive(Default, Clone)]
struct State {
    /// The server's half of the epoch, changed by a restore with the script.
    epoch: String,
    /// The account's half, changed when a device turns out to be ahead.
    account_epoch: String,
    version: i64,
    batches: HashSet<String>,
    decks: BTreeMap<String, (i64, DeckRow)>,
    deck_cards: BTreeMap<[String; 4], (i64, DeckCardRow)>,
    deck_categories: BTreeMap<[String; 2], (i64, DeckCategoriesRow)>,
    collection: BTreeMap<[String; 4], (i64, CollectionRow)>,
    groups: BTreeMap<String, (i64, GroupRow)>,
    group_cards: BTreeMap<[String; 5], (i64, GroupCardRow)>,
}

/// A [`MemoryServer`]'s data at one time, like a backup.
pub struct Snapshot(State);

impl Default for MemoryServer {
    fn default() -> Self {
        MemoryServer::with_page_rows(MAX_PAGE_ROWS)
    }
}

impl MemoryServer {
    pub fn with_page_rows(page_rows: usize) -> Self {
        MemoryServer {
            state: Mutex::new(State {
                epoch: ids::new_id(),
                account_epoch: ids::new_id(),
                ..State::default()
            }),
            page_rows,
            max_collection: usize::MAX,
        }
    }

    pub fn snapshot(&self) -> Snapshot {
        Snapshot(self.state.lock().unwrap().clone())
    }

    /// Go back to `snapshot`, as when restoring a backup. Without a new epoch,
    /// as when someone forgets tools/after-restore.sql.
    pub fn restore(&self, snapshot: &Snapshot, new_epoch: bool) {
        let mut state = self.state.lock().unwrap();
        *state = snapshot.0.clone();
        if new_epoch {
            state.epoch = ids::new_id();
        }
    }

    pub fn with_collection_limit(max_collection: usize) -> Self {
        MemoryServer {
            max_collection,
            ..MemoryServer::default()
        }
    }
}

impl State {
    /// What answers carry, as the real server makes it.
    fn epoch(&self) -> String {
        format!("{}:{}", self.epoch, self.account_epoch)
    }

    fn bump(&mut self) -> i64 {
        self.version += 1;
        self.version
    }

    fn apply(&mut self, changes: &Changes) {
        let now = ids::now_ms();
        for c in &changes.decks {
            let mut row = match self.decks.get(&c.id) {
                Some((_, row)) if row.deleted => continue,
                Some((_, row)) => row.clone(),
                None => DeckRow {
                    id: c.id.clone(),
                    name: String::new(),
                    format: None,
                    description: String::new(),
                    banner_card_id: None,
                    banner_position: None,
                    bracket: None,
                    public: false,
                    deleted: false,
                    created_at: c.created_at,
                    updated_at: now,
                },
            };
            if let Some(name) = &c.name {
                row.name.clone_from(name);
            }
            if let Some(format) = &c.format {
                row.format.clone_from(format);
            }
            if let Some(description) = &c.description {
                row.description.clone_from(description);
            }
            if let Some(banner) = &c.banner_card_id {
                row.banner_card_id.clone_from(banner);
            }
            if let Some(position) = c.banner_position {
                row.banner_position = position;
            }
            if let Some(bracket) = c.bracket {
                row.bracket = bracket;
            }
            if let Some(public) = c.public {
                row.public = public;
            }
            row.deleted = c.deleted;
            row.updated_at = now;
            let version = self.bump();
            self.decks.insert(c.id.clone(), (version, row));
        }
        for c in &changes.deck_cards {
            let key = [&c.deck_id, &c.board, &c.card_id, &c.finish].map(Clone::clone);
            if self.decks.get(&c.deck_id).is_none_or(|(_, d)| d.deleted)
                // Like the server: emptying a slot that isn't there keeps no row.
                || (c.quantity == 0 && !self.deck_cards.contains_key(&key))
            {
                continue;
            }
            let version = self.bump();
            self.deck_cards.insert(
                key,
                (
                    version,
                    DeckCardRow {
                        deck_id: c.deck_id.clone(),
                        board: c.board.clone(),
                        card_id: c.card_id.clone(),
                        finish: c.finish.clone(),
                        oracle_id: c.oracle_id.clone(),
                        quantity: c.quantity,
                        updated_at: now,
                    },
                ),
            );
        }
        for c in &changes.deck_categories {
            let key = [&c.deck_id, &c.oracle_id].map(Clone::clone);
            if self.decks.get(&c.deck_id).is_none_or(|(_, d)| d.deleted)
                || (c.categories.is_empty() && !self.deck_categories.contains_key(&key))
            {
                continue;
            }
            let version = self.bump();
            let row = DeckCategoriesRow {
                deck_id: c.deck_id.clone(),
                oracle_id: c.oracle_id.clone(),
                categories: c.categories.clone(),
                updated_at: now,
            };
            self.deck_categories.insert(key, (version, row));
        }
        for c in &changes.collection {
            let key = [
                c.card_id.clone(),
                c.finish.clone(),
                c.condition.clone(),
                c.lang.clone(),
            ];
            let had = self.collection.get(&key).map(|(_, r)| r.quantity);
            if had.is_none() && c.delta <= 0 {
                continue;
            }
            let had = had.unwrap_or(0);
            let version = self.bump();
            self.collection.insert(
                key,
                (
                    version,
                    CollectionRow {
                        card_id: c.card_id.clone(),
                        finish: c.finish.clone(),
                        condition: c.condition.clone(),
                        lang: c.lang.clone(),
                        oracle_id: c.oracle_id.clone(),
                        quantity: (had + c.delta).clamp(0, MAX_QUANTITY),
                        updated_at: now,
                    },
                ),
            );
        }
        for c in &changes.groups {
            let mut row = match self.groups.get(&c.id) {
                Some((_, row)) if row.deleted => continue,
                Some((_, row)) => row.clone(),
                None => GroupRow {
                    id: c.id.clone(),
                    name: String::new(),
                    kind: c.kind.clone(),
                    deleted: false,
                    created_at: c.created_at,
                    updated_at: now,
                },
            };
            if let Some(name) = &c.name {
                row.name.clone_from(name);
            }
            row.deleted = c.deleted;
            row.updated_at = now;
            let version = self.bump();
            self.groups.insert(c.id.clone(), (version, row));
        }
        for c in &changes.group_cards {
            let key = [&c.group_id, &c.card_id, &c.finish, &c.condition, &c.lang].map(Clone::clone);
            if self.groups.get(&c.group_id).is_none_or(|(_, g)| g.deleted)
                || (c.quantity == 0 && !self.group_cards.contains_key(&key))
            {
                continue;
            }
            let version = self.bump();
            let row = GroupCardRow {
                group_id: c.group_id.clone(),
                card_id: c.card_id.clone(),
                finish: c.finish.clone(),
                condition: c.condition.clone(),
                lang: c.lang.clone(),
                oracle_id: c.oracle_id.clone(),
                quantity: c.quantity,
                updated_at: now,
            };
            self.group_cards.insert(key, (version, row));
        }
    }
}

impl Transport for MemoryServer {
    fn sync(&self, request: &SyncRequest) -> Result<SyncResponse, ApiError> {
        let mut state = self.state.lock().unwrap();
        let other_epoch = request.epoch.as_ref().is_some_and(|e| *e != state.epoch());
        if !other_epoch && request.cursor > state.version {
            // Restored without a new epoch: as the server does, give the
            // account one.
            state.account_epoch = ids::new_id();
        }
        if other_epoch || request.cursor > state.version {
            return Err(ApiError::Server(ErrorBody {
                code: ErrorCode::Resync,
                message: "restored".into(),
            }));
        }
        if let Some(batch) = &request.batch {
            batch.check().map_err(|message| {
                ApiError::Server(ErrorBody {
                    code: ErrorCode::Invalid,
                    message: message.into(),
                })
            })?;
            if !state.batches.contains(&batch.id) {
                let mut next = state.clone();
                next.apply(&batch.changes);
                let entries =
                    |s: &State| s.collection.values().filter(|r| r.1.quantity > 0).count();
                if entries(&next) > self.max_collection && entries(&next) > entries(&state) {
                    return Err(ApiError::Server(ErrorBody {
                        code: ErrorCode::AccountFull,
                        message: "full".into(),
                    }));
                }
                next.batches.insert(batch.id.clone());
                *state = next;
            }
        }
        let mut versions: Vec<i64> = (state.decks.values().map(|r| r.0))
            .chain(state.deck_cards.values().map(|r| r.0))
            .chain(state.deck_categories.values().map(|r| r.0))
            .chain(state.collection.values().map(|r| r.0))
            .chain(state.groups.values().map(|r| r.0))
            .chain(state.group_cards.values().map(|r| r.0))
            .filter(|v| *v > request.cursor)
            .collect();
        versions.sort_unstable();
        let more = versions.len() > self.page_rows;
        versions.truncate(self.page_rows);
        let cursor = versions.last().copied().unwrap_or(request.cursor);
        let page = request.cursor + 1..=cursor;
        fn rows<K, R: Clone>(
            map: &BTreeMap<K, (i64, R)>,
            page: &std::ops::RangeInclusive<i64>,
        ) -> Vec<R> {
            let mut rows: Vec<_> = map.values().filter(|r| page.contains(&r.0)).collect();
            rows.sort_by_key(|r| r.0);
            rows.into_iter().map(|r| r.1.clone()).collect()
        }
        Ok(SyncResponse {
            cursor,
            more,
            epoch: state.epoch(),
            decks: rows(&state.decks, &page),
            deck_cards: rows(&state.deck_cards, &page),
            deck_categories: rows(&state.deck_categories, &page),
            collection: rows(&state.collection, &page),
            groups: rows(&state.groups, &page),
            group_cards: rows(&state.group_cards, &page),
        })
    }
}

/// Loses requests and responses, and runs `during` while one is under way.
struct Flaky<'a, T> {
    inner: &'a T,
    rng: Mutex<&'a mut Rng>,
    during: &'a dyn Fn(&mut Rng),
}

impl<T: Transport> Transport for Flaky<'_, T> {
    fn sync(&self, request: &SyncRequest) -> Result<SyncResponse, ApiError> {
        let mut rng = self.rng.lock().unwrap();
        if rng.chance(10) {
            return Err(ApiError::Offline("request lost".into()));
        }
        let response = self.inner.sync(request);
        if rng.chance(30) {
            (self.during)(&mut rng);
        }
        if rng.chance(15) {
            return Err(ApiError::Offline("response lost".into()));
        }
        response
    }
}

/// Printings in the test catalog; every two are the same card.
pub const CARDS: usize = 6;

pub fn card_id(i: usize) -> String {
    format!("00000000-0000-4000-8000-{i:012}")
}

fn oracle_id(i: usize) -> String {
    format!("00000000-0000-4000-9000-{:012}", i / 2)
}

/// A user database with a small catalog whose ids are real UUIDs.
pub fn device() -> Connection {
    let conn = db::open_user_in_memory().unwrap();
    add_test_cards(&conn);
    conn
}

/// The test catalog's cards, into `conn`'s `cards`.
pub fn add_test_cards(conn: &Connection) {
    for i in 0..CARDS {
        let name = format!("Card {}", (b'A' + (i / 2) as u8) as char);
        conn.execute(
            "INSERT INTO cards (id, oracle_id, name, name_folded, set_code, set_name,
                                collector_number, lang, rarity, released_at, layout, type_line,
                                cmc, colors, color_identity, finishes)
             VALUES (?1, ?2, ?3, ?5, 'tst', 'Test', ?4, 'en', 'common', '2020-01-01',
                     'normal', 'Instant', 1, 0, 0, '[\"nonfoil\",\"foil\"]')",
            params![
                card_id(i),
                oracle_id(i),
                name,
                i.to_string(),
                text::fold(&name)
            ],
        )
        .unwrap();
    }
}

pub fn link_device(conn: &Connection, account: &scrollrack_protocol::Account) {
    account::link(
        conn,
        account,
        "https://test.invalid",
        "key",
        CollectionChoice::Combine,
    )
    .unwrap();
}

type Collection = BTreeMap<[String; 4], i64>;

pub fn collection_of(conn: &Connection) -> Collection {
    conn.prepare(
        "SELECT card_id, finish, condition, lang, quantity FROM collection_cards
         WHERE deleted_at IS NULL",
    )
    .unwrap()
    .query_map([], |r| {
        Ok(([r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?], r.get(4)?))
    })
    .unwrap()
    .collect::<Result<_, _>>()
    .unwrap()
}

/// Everything the user can see of their decks: fields, cards with quantities,
/// and their categories.
pub fn decks_of(conn: &Connection) -> BTreeMap<String, Vec<String>> {
    let mut out: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut add = |sql: &str| {
        let mut stmt = conn.prepare(sql).unwrap();
        let mut rows = stmt.query([]).unwrap();
        while let Some(r) = rows.next().unwrap() {
            out.entry(r.get(0).unwrap())
                .or_default()
                .push(r.get(1).unwrap());
        }
    };
    add(
        "SELECT id, name || '|' || coalesce(format, '-') || '|' || description
                || '|' || coalesce(banner_card_id, '-')
                || '|' || coalesce(banner_position, '-')
                || '|' || coalesce(bracket, '-')
                || '|' || iif(public, 'public', 'private') FROM decks
         WHERE deleted_at IS NULL",
    );
    add(
        "SELECT deck_id, board || '|' || card_id || '|' || finish || '|' || quantity FROM deck_cards
         WHERE deleted_at IS NULL ORDER BY board, card_id, finish",
    );
    add("SELECT deck_id, oracle_id || '|' || categories FROM deck_categories ORDER BY oracle_id");
    out
}

/// Every group's name and kind, and cards with quantities.
pub fn groups_of(conn: &Connection) -> BTreeMap<String, Vec<String>> {
    let mut out: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for sql in [
        "SELECT id, name || '|' || kind FROM card_groups WHERE deleted_at IS NULL",
        "SELECT group_id, card_id || '|' || finish || '|' || condition || '|' || lang || '|'
                          || quantity
         FROM group_cards WHERE deleted_at IS NULL ORDER BY card_id, finish, condition, lang",
    ] {
        let mut stmt = conn.prepare(sql).unwrap();
        let mut rows = stmt.query([]).unwrap();
        while let Some(r) = rows.next().unwrap() {
            out.entry(r.get(0).unwrap())
                .or_default()
                .push(r.get(1).unwrap());
        }
    }
    out
}

/// Entries in groups of owned cards with more copies than the collection has.
fn overfull_groups(conn: &Connection) -> i64 {
    conn.query_row(
        "SELECT count(*) FROM group_cards gc JOIN card_groups g ON g.id = gc.group_id
         LEFT JOIN collection_cards c
           ON c.card_id = gc.card_id AND c.finish = gc.finish AND c.condition = gc.condition
              AND c.lang = gc.lang AND c.deleted_at IS NULL
         WHERE g.kind = 'owned' AND gc.deleted_at IS NULL
           AND gc.quantity > coalesce(c.quantity, 0)",
        [],
        |r| r.get(0),
    )
    .unwrap()
}

/// One random edit to the groups, which leaves the collection alone.
fn edit_groups(conn: &Connection, rng: &mut Rng) {
    let slot = Slot {
        finish: *rng.pick(&[Finish::Nonfoil, Finish::Foil]),
        ..Slot::new(card_id(rng.below(CARDS)))
    };
    let all = groups::list(conn).unwrap();
    let group = all.get(rng.below(4)).map(|g| g.group.id.clone());
    match (rng.below(14), group) {
        (0, _) | (_, None) => {
            let kind = *rng.pick(&Kind::ALL);
            groups::create(conn, &format!("Group {}", rng.below(100)), kind).unwrap();
        }
        (1, Some(g)) => groups::rename(conn, &g, &format!("Name {}", rng.below(100))).unwrap(),
        (2, Some(g)) => {
            if rng.chance(30) {
                groups::delete(conn, &g).unwrap();
            }
        }
        (3, Some(g)) => {
            groups::add(conn, &g, &slot, -1).unwrap();
        }
        (4, Some(g)) => {
            let from = all.get(rng.below(4)).map(|g| g.group.id.as_str());
            groups::add_matching(conn, &g, from, "").unwrap();
        }
        (5, Some(g)) => {
            let list = "2 Card A\n1 Card B *F*\n3 Card C (TST) 4";
            groups::import_text(conn, &g, list, ImportFrom::Collection).unwrap();
        }
        (_, Some(g)) => match groups::add(conn, &g, &slot, 1 + rng.below(3) as i32) {
            Ok(_) | Err(groups::Error::NotOwned { .. }) => {}
            Err(e) => panic!("{e}"),
        },
    }
}

/// One random edit to the categories of a deck's cards.
fn edit_categories(conn: &Connection, rng: &mut Rng, deck: &str) {
    const NAMES: [&str; 5] = ["Ramp", "ramp", "Card draw", "Removal", "Élan"];
    let card = oracle_id(rng.below(CARDS));
    let name = rng.pick(&NAMES).to_string();
    match rng.below(6) {
        0..=2 => drop(categories::add(conn, deck, &card, &[name]).unwrap()),
        3 => drop(categories::remove(conn, deck, &card, &[name]).unwrap()),
        4 => categories::rename(conn, deck, &name, rng.pick(&NAMES)).unwrap(),
        _ => categories::delete(conn, deck, &name).unwrap(),
    }
}

/// One random edit through the functions the apps use. With `additive`, the
/// collection never loses copies another device may have removed too, so the
/// exact total is known.
fn edit(conn: &Connection, rng: &mut Rng, additive: bool, net: &Mutex<Collection>) {
    if rng.chance(30) {
        return edit_groups(conn, rng);
    }
    let before = collection_of(conn);
    let card = card_id(rng.below(CARDS));
    let slot = Slot {
        finish: *rng.pick(&[Finish::Nonfoil, Finish::Foil]),
        condition: *rng.pick(&[Condition::NearMint, Condition::LightlyPlayed]),
        ..Slot::new(card.clone())
    };
    let deck = decks::list_decks(conn)
        .unwrap()
        .get(rng.below(4))
        .map(|d| d.deck.id.clone());
    let deck_slot = decks::Slot {
        finish: Some(slot.finish),
        ..decks::Slot::new(*rng.pick(&[Board::Main, Board::Sideboard]), card.clone())
    };
    match (rng.below(if additive { 13 } else { 17 }), deck) {
        (0..=2, _) => {
            collection::add(conn, &slot, 1 + rng.below(3) as i32).unwrap();
        }
        (3, _) | (4..=12, None) => {
            decks::create_deck(conn, &format!("Deck {}", rng.below(100)), None).unwrap();
        }
        (4, Some(d)) => {
            let update = DeckUpdate {
                name: rng.chance(50).then(|| format!("Name {}", rng.below(100))),
                format: rng
                    .chance(50)
                    .then(|| rng.chance(50).then(|| "modern".to_string())),
                description: rng.chance(50).then(|| format!("Text {}", rng.below(100))),
                banner_card_id: rng.chance(50).then(|| rng.chance(50).then(|| card.clone())),
                banner_position: (rng.chance(50))
                    .then(|| rng.chance(50).then(|| rng.below(1000) as i64)),
                bracket: (rng.chance(50)).then(|| rng.chance(50).then(|| *rng.pick(&Bracket::ALL))),
                public: rng.chance(50).then(|| rng.chance(50)),
            };
            decks::update_deck(conn, &d, &update).unwrap();
        }
        (5 | 6, Some(d)) => {
            decks::set_quantity(conn, &d, &deck_slot, rng.below(5) as u32).unwrap();
        }
        (7, Some(d)) => {
            decks::add_card(conn, &d, &deck_slot, 1).unwrap();
        }
        (8, Some(d)) => {
            if rng.chance(50) {
                decks::move_card(conn, &d, &deck_slot, Board::Sideboard, 2).unwrap();
            } else {
                decks::set_finish(conn, &d, &deck_slot, Finish::Foil, 2).unwrap();
            }
        }
        (9, Some(d)) => {
            // The other printing of the same card.
            let i = (0..CARDS).find(|i| card_id(*i) == card).unwrap();
            decks::set_printing(conn, &d, &deck_slot, &card_id(i ^ 1)).unwrap();
        }
        (10, Some(d)) => {
            if rng.chance(30) {
                decks::delete_deck(conn, &d).unwrap();
            }
        }
        (11 | 12, Some(d)) => edit_categories(conn, rng, &d),
        (13 | 14, _) => {
            collection::set_quantity(conn, &slot, rng.below(4) as u32).unwrap();
        }
        (15, _) => {
            let entries = collection::entries_for_card(conn, &oracle_id(rng.below(CARDS))).unwrap();
            if let Some(e) = entries.first() {
                collection::update_entry(conn, &e.id, &slot).unwrap();
            }
        }
        _ => {
            collection::import_text(conn, "2 Card A\n1 Card B *F*", ImportMode::Replace).unwrap();
        }
    }
    let after = collection_of(conn);
    let mut net = net.lock().unwrap();
    for key in before.keys().chain(after.keys()).collect::<HashSet<_>>() {
        let change = after.get(key).unwrap_or(&0) - before.get(key).unwrap_or(&0);
        *net.entry(key.clone()).or_default() += change;
    }
}

/// Random edits and flaky syncs on one device per transport, all on the same
/// (empty) account, then a few clean syncs. Panics unless every device ends
/// up with the same data, with nothing left to send and, when `additive`,
/// with every copy added anywhere.
pub fn check_convergence<T: Transport>(
    account: &scrollrack_protocol::Account,
    transports: &[T],
    seed: u64,
    steps: usize,
    additive: bool,
) {
    let mut rng = Rng(seed);
    let net = Mutex::new(Collection::new());
    let devices: Vec<Connection> = transports.iter().map(|_| device()).collect();
    for conn in &devices {
        // Some already have data when they sign in.
        for _ in 0..rng.below(4) {
            edit(conn, &mut rng, additive, &net);
        }
        link_device(conn, account);
    }
    for _ in 0..steps {
        let i = rng.below(devices.len());
        if rng.chance(60) {
            edit(&devices[i], &mut rng, additive, &net);
        } else {
            let flaky = Flaky {
                inner: &transports[i],
                rng: Mutex::new(&mut rng),
                during: &|rng| edit(&devices[i], rng, additive, &net),
            };
            match sync(&devices[i], &flaky) {
                Ok(_) | Err(super::Error::Api(ApiError::Offline(_))) => {}
                Err(e) => panic!("seed {seed}: {e}"),
            }
        }
    }
    for _ in 0..2 {
        for (conn, server) in devices.iter().zip(transports) {
            sync(conn, server).unwrap_or_else(|e| panic!("seed {seed}: {e}"));
        }
    }
    let (collection, decks) = (collection_of(&devices[0]), decks_of(&devices[0]));
    let groups = groups_of(&devices[0]);
    for (i, conn) in devices.iter().enumerate() {
        assert_eq!(collection_of(conn), collection, "seed {seed}, device {i}");
        assert_eq!(decks_of(conn), decks, "seed {seed}, device {i}");
        assert_eq!(groups_of(conn), groups, "seed {seed}, device {i}");
        assert_eq!(overfull_groups(conn), 0, "seed {seed}, device {i}");
        assert!(
            !engine::has_local_changes(conn).unwrap(),
            "seed {seed}, device {i}"
        );
    }
    if additive {
        let mut expected = net.into_inner().unwrap();
        expected.retain(|_, q| *q > 0);
        assert_eq!(collection, expected, "seed {seed}");
    }
}
