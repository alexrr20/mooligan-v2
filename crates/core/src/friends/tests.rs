use std::cell::RefCell;
use std::collections::BTreeMap;
use std::sync::Mutex;

use rusqlite::{Connection, params};
use scrollrack_protocol::{Account, ErrorBody};

use super::*;
use crate::collection::{CollectionEntry, Slot, Sort};
use crate::model::{Condition, Finish};
use crate::sync::account::CollectionChoice;
use crate::sync::testkit::{card_id, device, link_device};

fn account(id: &str) -> Account {
    Account {
        id: id.into(),
        email: format!("{id}@example.com"),
        decks: 0,
        collection_copies: 0,
    }
}

fn signed_in() -> Connection {
    let conn = device();
    link_device(&conn, &account("me"));
    conn
}

fn me(conn: &Connection) -> Identity {
    account::current(conn).unwrap().unwrap().identity()
}

fn refresh_now(conn: &Connection, server: &impl SocialServer) -> Refreshed {
    refresh(conn, server, &me(conn)).unwrap()
}

fn refused(code: ErrorCode) -> ApiError {
    ApiError::Server(ErrorBody {
        code,
        message: String::new(),
    })
}

/// A friend, as the server keeps them.
#[derive(Clone)]
struct Person {
    username: String,
    shares: bool,
    epoch: String,
    version: i64,
    /// By slot: the version of its last change, and the row.
    rows: BTreeMap<[String; 4], (i64, CollectionRow)>,
    /// By id.
    groups: BTreeMap<String, (i64, GroupRow)>,
    /// By group and card.
    group_cards: BTreeMap<[String; 2], (i64, GroupCardRow)>,
}

impl Person {
    fn live(&self) -> BTreeMap<[String; 4], i64> {
        (self.rows.iter())
            .filter(|(_, (_, r))| r.quantity > 0)
            .map(|(k, (_, r))| (k.clone(), r.quantity))
            .collect()
    }
}

#[derive(Default)]
struct State {
    profile: Profile,
    friends: BTreeMap<String, Person>,
    incoming: Vec<FriendRequest>,
    outgoing: Vec<FriendRequest>,
    blocked: Vec<BlockedPerson>,
    decks: Vec<OwnDeckStats>,
    /// Answers for the next reads of a friend's collection, by friend.
    failures: Vec<(String, ApiError)>,
    /// Every read of a friend's collection.
    requests: Vec<(String, FriendCollectionRequest)>,
}

/// One account's view of the server, following the protocol's rules for
/// friends.
struct FakeServer {
    state: Mutex<State>,
    page_rows: usize,
}

impl FakeServer {
    fn new() -> Self {
        FakeServer::with_page_rows(1000)
    }

    fn with_page_rows(page_rows: usize) -> Self {
        FakeServer {
            state: Mutex::default(),
            page_rows,
        }
    }

    fn befriend(&self, id: &str, shares: bool) {
        self.state.lock().unwrap().friends.insert(
            id.into(),
            Person {
                username: format!("user_{id}"),
                shares,
                epoch: ids::new_id(),
                version: 0,
                rows: BTreeMap::new(),
                groups: BTreeMap::new(),
                group_cards: BTreeMap::new(),
            },
        );
    }

    fn with<R>(&self, f: impl FnOnce(&mut State) -> R) -> R {
        f(&mut self.state.lock().unwrap())
    }

    fn person(&self, id: &str) -> Person {
        self.with(|s| s.friends[id].clone())
    }

    /// Set a slot of the friend `id`'s collection (nonfoil, nm, en).
    fn set(&self, id: &str, card: usize, quantity: i64) {
        self.with(|s| {
            let p = s.friends.get_mut(id).unwrap();
            p.version += 1;
            let row = CollectionRow {
                card_id: card_id(card),
                finish: "nonfoil".into(),
                condition: "nm".into(),
                lang: "en".into(),
                oracle_id: format!("oracle-{}", card / 2),
                quantity,
                updated_at: p.version,
            };
            let key = [
                row.card_id.clone(),
                row.finish.clone(),
                row.condition.clone(),
                row.lang.clone(),
            ];
            p.rows.insert(key, (p.version, row));
        });
    }

    /// Make a group of the friend `id`, or rename it; without a name, delete
    /// it.
    fn set_group(&self, id: &str, group: &str, name: Option<&str>) {
        self.with(|s| {
            let p = s.friends.get_mut(id).unwrap();
            p.version += 1;
            let row = GroupRow {
                id: group.into(),
                name: name.unwrap_or_default().into(),
                kind: if group == "wish" { "wanted" } else { "owned" }.into(),
                deleted: name.is_none(),
                created_at: 1,
                updated_at: p.version,
            };
            p.groups.insert(group.into(), (p.version, row));
            if name.is_none() {
                p.group_cards.retain(|k, _| k[0] != group);
            }
        });
    }

    /// Set a card's copies in a group of the friend `id` (nonfoil, nm, en).
    fn set_in_group(&self, id: &str, group: &str, card: usize, quantity: i64) {
        self.with(|s| {
            let p = s.friends.get_mut(id).unwrap();
            p.version += 1;
            let row = GroupCardRow {
                group_id: group.into(),
                card_id: card_id(card),
                finish: "nonfoil".into(),
                condition: "nm".into(),
                lang: "en".into(),
                oracle_id: format!("oracle-{}", card / 2),
                quantity,
                updated_at: p.version,
            };
            let key = [group.into(), row.card_id.clone()];
            p.group_cards.insert(key, (p.version, row));
        });
    }

    fn fail_next(&self, id: &str, error: ApiError) {
        self.with(|s| s.failures.push((id.into(), error)));
    }

    fn take_requests(&self) -> Vec<(String, FriendCollectionRequest)> {
        self.with(|s| std::mem::take(&mut s.requests))
    }
}

impl SocialServer for FakeServer {
    fn social(&self) -> Result<Social, ApiError> {
        let s = self.state.lock().unwrap();
        let mut friends: Vec<Friend> = (s.friends.iter())
            .map(|(id, p)| Friend {
                id: id.clone(),
                username: p.username.clone(),
                since: 1,
                collection: p.shares.then(|| SharedCollection {
                    version: p.version,
                    epoch: p.epoch.clone(),
                }),
            })
            .collect();
        friends.sort_by(|a, b| a.username.cmp(&b.username));
        Ok(Social {
            profile: s.profile.clone(),
            friends,
            incoming: s.incoming.clone(),
            outgoing: s.outgoing.clone(),
            blocked: s.blocked.clone(),
            decks: s.decks.clone(),
        })
    }

    fn friend_collection(
        &self,
        friend_id: &str,
        request: &FriendCollectionRequest,
    ) -> Result<FriendCollectionPage, ApiError> {
        let mut s = self.state.lock().unwrap();
        s.requests.push((friend_id.into(), request.clone()));
        if let Some(i) = s.failures.iter().position(|(id, _)| id == friend_id) {
            return Err(s.failures.remove(i).1);
        }
        let p = match s.friends.get(friend_id) {
            Some(p) if p.shares => p,
            _ => return Err(refused(ErrorCode::NotFound)),
        };
        if request.epoch.as_ref().is_some_and(|e| *e != p.epoch) || request.cursor > p.version {
            return Err(refused(ErrorCode::Resync));
        }
        let mut versions: Vec<i64> = (p.rows.values().map(|r| r.0))
            .chain(p.groups.values().map(|r| r.0))
            .chain(p.group_cards.values().map(|r| r.0))
            .filter(|v| *v > request.cursor)
            .collect();
        versions.sort_unstable();
        let more = versions.len() > self.page_rows;
        versions.truncate(self.page_rows);
        let cursor = versions.last().copied().unwrap_or(request.cursor);
        let page = request.cursor + 1..=cursor;
        Ok(FriendCollectionPage {
            cursor,
            more,
            epoch: p.epoch.clone(),
            collection: rows_in(p.rows.values(), &page),
            groups: rows_in(p.groups.values(), &page),
            group_cards: rows_in(p.group_cards.values(), &page),
        })
    }
}

/// The rows with a version in `page`, in order.
fn rows_in<'a, T: Clone + 'a>(
    rows: impl Iterator<Item = &'a (i64, T)>,
    page: &std::ops::RangeInclusive<i64>,
) -> Vec<T> {
    let mut rows: Vec<_> = rows.filter(|(v, _)| page.contains(v)).collect();
    rows.sort_by_key(|(v, _)| *v);
    rows.into_iter().map(|(_, r)| r.clone()).collect()
}

/// Runs `during` once, after the server answered the first read of a
/// friend's collection (or of the social state, with `on_social`): another
/// process doing something meanwhile.
struct Meanwhile<'a, F: FnOnce()> {
    server: &'a FakeServer,
    during: RefCell<Option<F>>,
    on_social: bool,
}

impl<'a, F: FnOnce()> Meanwhile<'a, F> {
    fn new(server: &'a FakeServer, on_social: bool, during: F) -> Self {
        Meanwhile {
            server,
            during: RefCell::new(Some(during)),
            on_social,
        }
    }

    fn run(&self) {
        if let Some(during) = self.during.borrow_mut().take() {
            during();
        }
    }
}

impl<F: FnOnce()> SocialServer for Meanwhile<'_, F> {
    fn social(&self) -> Result<Social, ApiError> {
        let answer = self.server.social();
        if self.on_social {
            self.run();
        }
        answer
    }

    fn friend_collection(
        &self,
        friend_id: &str,
        request: &FriendCollectionRequest,
    ) -> Result<FriendCollectionPage, ApiError> {
        let answer = self.server.friend_collection(friend_id, request);
        if !self.on_social {
            self.run();
        }
        answer
    }
}

/// The local copy of `friend`'s collection: slot → quantity.
fn copy(conn: &Connection, friend: &str) -> BTreeMap<[String; 4], i64> {
    conn.prepare(
        "SELECT card_id, finish, condition, lang, quantity FROM friend_collection
         WHERE friend_id = ?1",
    )
    .unwrap()
    .query_map([friend], |r| {
        Ok(([r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?], r.get(4)?))
    })
    .unwrap()
    .collect::<Result<_, _>>()
    .unwrap()
}

/// The local copy of `friend`'s groups: name → copies.
fn groups_copy(conn: &Connection, friend: &str) -> Vec<(String, u32)> {
    (groups(conn, friend).unwrap().into_iter())
        .map(|g| (g.group.name, g.copies))
        .collect()
}

/// Where the copy of `friend`'s collection is read up to.
fn cursor(conn: &Connection, friend: &str) -> (i64, Option<String>) {
    conn.query_row(
        "SELECT collection_cursor, collection_epoch FROM friends WHERE id = ?1",
        [friend],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )
    .unwrap()
}

fn count(conn: &Connection, table: &str) -> i64 {
    conn.query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r.get(0))
        .unwrap()
}

/// Nothing of friends is kept.
fn assert_empty(conn: &Connection) {
    for table in [
        "social_profile",
        "friends",
        "friend_requests",
        "friend_blocks",
        "social_decks",
        "friend_collection",
        "friend_groups",
        "friend_group_cards",
    ] {
        assert_eq!(count(conn, table), 0, "{table}");
    }
}

fn request(cursor: i64, epoch: Option<&str>) -> FriendCollectionRequest {
    FriendCollectionRequest {
        cursor,
        epoch: epoch.map(Into::into),
    }
}

// ---------------------------------------------------------------------------
// Refreshing

#[test]
fn the_first_refresh_keeps_everything() {
    let conn = signed_in();
    assert_eq!(snapshot(&conn).unwrap(), None, "before the first refresh");
    let server = FakeServer::new();
    server.befriend("ann", true);
    server.befriend("bob", false);
    server.set("ann", 0, 2);
    server.set("ann", 2, 1);
    server.with(|s| {
        s.profile = Profile {
            username: Some("me".into()),
            collection_visibility: Visibility::Friends,
            avatar_card_id: Some("bolt".into()),
            banner_card_id: None,
        };
        s.incoming = vec![FriendRequest {
            id: "cat".into(),
            username: "user_cat".into(),
            created_at: 5,
        }];
        s.outgoing = vec![FriendRequest {
            id: "dan".into(),
            username: "user_dan".into(),
            created_at: 6,
        }];
        s.blocked = vec![BlockedPerson {
            id: "eve".into(),
            username: "user_eve".into(),
            created_at: 7,
        }];
    });

    let refreshed = refresh_now(&conn, &server);
    assert_eq!(
        refreshed,
        Refreshed {
            social_changed: true,
            collections_changed: vec!["ann".into()],
        }
    );
    let snap = snapshot(&conn).unwrap().unwrap();
    assert_eq!(snap.profile.username.as_deref(), Some("me"));
    assert_eq!(snap.profile.collection_visibility, Visibility::Friends);
    assert_eq!(snap.profile.avatar_card_id.as_deref(), Some("bolt"));
    assert_eq!(snap.profile.banner_card_id, None);
    let friends: Vec<_> = (snap.friends.iter())
        .map(|f| (f.id.as_str(), f.shares_collection, f.copies))
        .collect();
    assert_eq!(friends, [("ann", true, 3), ("bob", false, 0)]);
    assert!(snap.friends[0].collection_synced_at.is_some());
    assert_eq!(snap.friends[1].collection_synced_at, None);
    assert_eq!(snap.incoming[0].username, "user_cat");
    assert_eq!(snap.outgoing[0].username, "user_dan");
    assert_eq!(snap.blocked[0].username, "user_eve");
    assert!(snap.refreshed_at > 0);
    assert_eq!(copy(&conn, "ann"), server.person("ann").live());
    assert_eq!(server.take_requests(), [("ann".into(), request(0, None))]);

    // Nothing new: nothing to read, nothing changed.
    assert_eq!(refresh_now(&conn, &server), Refreshed::default());
    assert!(server.take_requests().is_empty());
    // A friend's new cards aren't a change of the social state.
    server.set("ann", 4, 1);
    let refreshed = refresh_now(&conn, &server);
    assert_eq!(refreshed.collections_changed, ["ann"]);
    assert!(!refreshed.social_changed);
}

#[test]
fn how_the_public_decks_are_doing_is_kept() {
    let conn = signed_in();
    let server = FakeServer::new();
    let stats = |views, likes, comments| DeckStats {
        views,
        likes,
        comments,
    };
    let answer = |decks: &[(&str, DeckStats)]| {
        server.with(|s| {
            s.decks = (decks.iter())
                .map(|(id, stats)| OwnDeckStats {
                    deck_id: id.to_string(),
                    stats: *stats,
                })
                .collect();
        });
        let refreshed = refresh_now(&conn, &server);
        let mut kept: Vec<_> = (snapshot(&conn).unwrap().unwrap().decks)
            .into_iter()
            .collect();
        kept.sort_by(|a, b| a.0.cmp(&b.0));
        (refreshed.social_changed, kept)
    };
    let of = |id: &str, stats| (id.to_string(), stats);
    assert_eq!(answer(&[]).1, []);
    let two = [("burn", stats(9, 2, 1)), ("elves", stats(0, 0, 0))];
    let kept = vec![of("burn", two[0].1), of("elves", two[1].1)];
    assert_eq!(answer(&two), (true, kept.clone()));
    assert_eq!(answer(&two), (false, kept));
    // One more view of one, and the other isn't public any more.
    let one = stats(10, 2, 1);
    assert_eq!(answer(&[("burn", one)]), (true, vec![of("burn", one)]));
}

#[test]
fn new_entries_merge_and_a_new_epoch_replaces_the_copy() {
    let conn = signed_in();
    let server = FakeServer::new();
    server.befriend("ann", true);
    server.set("ann", 0, 2);
    server.set("ann", 1, 1);
    refresh_now(&conn, &server);
    let backup = server.person("ann");
    let epoch = backup.epoch.clone();
    server.take_requests();

    server.set("ann", 0, 5);
    server.set("ann", 1, 0);
    server.set("ann", 2, 3);
    assert_eq!(refresh_now(&conn, &server).collections_changed, ["ann"]);
    assert_eq!(
        server.take_requests(),
        [("ann".into(), request(2, Some(&epoch)))]
    );
    assert_eq!(copy(&conn, "ann"), server.person("ann").live());
    assert_eq!(copy(&conn, "ann").len(), 2, "the emptied slot is gone");
    assert_eq!(cursor(&conn, "ann"), (5, Some(epoch.clone())));

    // Restored from a backup from before these changes.
    server.with(|s| {
        s.friends.insert(
            "ann".into(),
            Person {
                epoch: ids::new_id(),
                ..backup
            },
        )
    });
    refresh_now(&conn, &server);
    assert_eq!(server.take_requests(), [("ann".into(), request(0, None))]);
    assert_eq!(copy(&conn, "ann"), server.person("ann").live());
    assert_eq!(cursor(&conn, "ann"), (2, Some(server.person("ann").epoch)));
}

#[test]
fn groups_come_with_the_collection() {
    // One row a page: cards come without the group they're in, if it was
    // renamed since.
    for page_rows in [1, 2, 1000] {
        let conn = signed_in();
        let server = FakeServer::with_page_rows(page_rows);
        server.befriend("ann", true);
        server.befriend("bob", true);
        server.set("ann", 0, 3);
        server.set_group("ann", "bind", Some("Binder"));
        server.set_in_group("ann", "bind", 0, 2);
        server.set_group("ann", "wish", Some("A wishlist"));
        server.set_in_group("ann", "wish", 4, 1);
        server.set_in_group("ann", "wish", 5, 1);
        server.set_group("ann", "bind", Some("Trades"));
        server.set_group("bob", "bind", Some("Bob's"));
        assert_eq!(
            refresh_now(&conn, &server).collections_changed,
            ["ann", "bob"]
        );
        let named = |groups: &[(&str, u32)]| -> Vec<(String, u32)> {
            groups.iter().map(|(g, n)| (g.to_string(), *n)).collect()
        };
        assert_eq!(
            groups_copy(&conn, "ann"),
            named(&[("Trades", 2), ("A wishlist", 2)])
        );
        assert_eq!(groups_copy(&conn, "bob"), named(&[("Bob's", 0)]));
        // They're not the user's, and don't add to what ann has.
        assert!(crate::groups::list(&conn).unwrap().is_empty());
        assert!(!crate::sync::engine::has_local_changes(&conn).unwrap());
        assert_eq!(snapshot(&conn).unwrap().unwrap().friends[0].copies, 3);

        // A change of only the groups is one too.
        server.set_in_group("ann", "wish", 4, 0);
        server.set_in_group("ann", "wish", 5, 3);
        server.set_group("ann", "bind", None);
        assert_eq!(refresh_now(&conn, &server).collections_changed, ["ann"]);
        assert_eq!(groups_copy(&conn, "ann"), named(&[("A wishlist", 3)]));
        assert_eq!(count(&conn, "friend_group_cards"), 1);
        assert_eq!(refresh_now(&conn, &server), Refreshed::default());

        // Restored from a backup: replaced, like the collection.
        server.with(|s| {
            let ann = s.friends.get_mut("ann").unwrap();
            ann.epoch = ids::new_id();
            ann.groups.clear();
            ann.group_cards.clear();
        });
        refresh_now(&conn, &server);
        assert!(groups_copy(&conn, "ann").is_empty());
        assert_eq!(count(&conn, "friend_group_cards"), 0);

        // They go with the collection.
        server.set_group("ann", "bind", Some("Binder"));
        server.set_in_group("ann", "bind", 0, 1);
        refresh_now(&conn, &server);
        assert_eq!(groups_copy(&conn, "ann"), named(&[("Binder", 1)]));
        server.with(|s| s.friends.get_mut("ann").unwrap().shares = false);
        refresh_now(&conn, &server);
        assert!(groups_copy(&conn, "ann").is_empty());
        assert_eq!(count(&conn, "friend_group_cards"), 0);
        server.with(|s| s.friends.remove("bob"));
        refresh_now(&conn, &server);
        assert_eq!(count(&conn, "friend_groups"), 0);
    }
}

#[test]
fn a_collection_is_read_in_pages() {
    let conn = signed_in();
    let server = FakeServer::with_page_rows(2);
    server.befriend("ann", true);
    for card in 0..5 {
        server.set("ann", card, 1 + card as i64);
    }
    refresh_now(&conn, &server);
    let epoch = server.person("ann").epoch;
    let cursors: Vec<_> = server.take_requests().into_iter().map(|r| r.1).collect();
    assert_eq!(
        cursors,
        [
            request(0, None),
            request(2, Some(&epoch)),
            request(4, Some(&epoch))
        ]
    );
    assert_eq!(copy(&conn, "ann"), server.person("ann").live());
    assert_eq!(cursor(&conn, "ann").0, 5);
}

#[test]
fn a_resync_reads_everything_again_once() {
    let conn = signed_in();
    let server = FakeServer::new();
    server.befriend("ann", true);
    for card in 0..4 {
        server.set("ann", card, 1);
    }
    refresh_now(&conn, &server);
    server.take_requests();

    // Restored without a new epoch: the copy is ahead of the server.
    server.with(|s| {
        let p = s.friends.get_mut("ann").unwrap();
        p.rows.retain(|_, (v, _)| *v <= 2);
        p.version = 2;
    });
    let epoch = server.person("ann").epoch;
    refresh_now(&conn, &server);
    assert_eq!(
        server.take_requests(),
        [
            ("ann".into(), request(4, Some(&epoch))),
            ("ann".into(), request(0, None))
        ]
    );
    assert_eq!(copy(&conn, "ann"), server.person("ann").live());

    // A resync from the start too is an error, and changes nothing.
    server.set("ann", 5, 1);
    server.fail_next("ann", refused(ErrorCode::Resync));
    server.fail_next("ann", refused(ErrorCode::Resync));
    let before = (copy(&conn, "ann"), cursor(&conn, "ann"));
    let result = refresh(&conn, &server, &me(&conn));
    assert!(
        matches!(&result, Err(sync::Error::Api(e)) if e.code() == Some(ErrorCode::Resync)),
        "{result:?}"
    );
    assert_eq!((copy(&conn, "ann"), cursor(&conn, "ann")), before);
}

#[test]
fn a_failed_page_leaves_the_copy_as_it_was() {
    let conn = signed_in();
    let server = FakeServer::with_page_rows(1);
    server.befriend("ann", true);
    server.set("ann", 0, 1);
    refresh_now(&conn, &server);
    let before = (copy(&conn, "ann"), cursor(&conn, "ann"));

    server.set("ann", 1, 1);
    server.set("ann", 2, 1);
    // The first page arrives, the second doesn't.
    let failing = Meanwhile::new(&server, false, || {
        server.fail_next("ann", ApiError::Offline("lost".into()));
    });
    let result = refresh(&conn, &failing, &me(&conn));
    assert!(
        matches!(result, Err(sync::Error::Api(ApiError::Offline(_)))),
        "{result:?}"
    );
    assert_eq!((copy(&conn, "ann"), cursor(&conn, "ann")), before);

    refresh_now(&conn, &server);
    assert_eq!(copy(&conn, "ann"), server.person("ann").live());
}

#[test]
fn copies_go_when_access_ends() {
    let conn = signed_in();
    let server = FakeServer::new();
    for (i, id) in ["ann", "bob", "cat", "dan"].into_iter().enumerate() {
        server.befriend(id, true);
        server.set(id, i, 1);
    }
    refresh_now(&conn, &server);
    for id in ["ann", "bob", "cat", "dan"] {
        assert_eq!(copy(&conn, id).len(), 1, "{id}");
    }

    // ann makes hers private, bob unfriends us, we block cat.
    server.with(|s| {
        s.friends.get_mut("ann").unwrap().shares = false;
        s.friends.remove("bob");
        s.friends.remove("cat");
        s.blocked.push(BlockedPerson {
            id: "cat".into(),
            username: "user_cat".into(),
            created_at: 1,
        });
    });
    let refreshed = refresh_now(&conn, &server);
    assert!(refreshed.social_changed);
    assert_eq!(refreshed.collections_changed, ["ann", "bob", "cat"]);
    for id in ["ann", "bob", "cat"] {
        assert!(copy(&conn, id).is_empty(), "{id}");
    }
    assert_eq!(copy(&conn, "dan").len(), 1);
    let snap = snapshot(&conn).unwrap().unwrap();
    let friends: Vec<_> = (snap.friends.iter())
        .map(|f| {
            (
                f.id.as_str(),
                f.shares_collection,
                f.copies,
                f.collection_synced_at.is_some(),
            )
        })
        .collect();
    assert_eq!(friends, [("ann", false, 0, false), ("dan", true, 1, true)]);
    assert_eq!(cursor(&conn, "ann"), (0, None));

    // Shared again: read from the start.
    server.with(|s| s.friends.get_mut("ann").unwrap().shares = true);
    server.take_requests();
    refresh_now(&conn, &server);
    assert_eq!(server.take_requests(), [("ann".into(), request(0, None))]);
    assert_eq!(copy(&conn, "ann").len(), 1);
}

#[test]
fn a_collection_not_found_meanwhile_is_deleted() {
    let conn = signed_in();
    let server = FakeServer::new();
    server.befriend("ann", true);
    server.befriend("bob", true);
    server.set("ann", 0, 1);
    server.set("bob", 1, 1);
    refresh_now(&conn, &server);

    // Both have news, but ann stopped sharing after the social state was
    // read.
    server.set("ann", 2, 1);
    server.set("bob", 3, 1);
    server.fail_next("ann", refused(ErrorCode::NotFound));
    let refreshed = refresh_now(&conn, &server);
    assert_eq!(refreshed.collections_changed, ["ann", "bob"]);
    assert!(copy(&conn, "ann").is_empty());
    assert_eq!(cursor(&conn, "ann"), (0, None));
    assert_eq!(copy(&conn, "bob"), server.person("bob").live());
}

// ---------------------------------------------------------------------------
// Sign-ins

#[test]
fn signing_out_or_into_another_account_deletes_everything() {
    let conn = signed_in();
    let server = FakeServer::new();
    server.befriend("ann", true);
    server.set("ann", 0, 1);
    server.with(|s| {
        s.incoming.push(FriendRequest {
            id: "bob".into(),
            username: "user_bob".into(),
            created_at: 1,
        });
        s.decks.push(OwnDeckStats::default());
    });
    refresh_now(&conn, &server);
    assert_eq!(count(&conn, "friend_collection"), 1);
    assert_eq!(count(&conn, "social_decks"), 1);

    account::unlink(&conn).unwrap();
    assert_empty(&conn);
    assert_eq!(snapshot(&conn).unwrap(), None);

    // Back into the same account: read again from the start.
    link_device(&conn, &account("me"));
    server.take_requests();
    let refreshed = refresh_now(&conn, &server);
    assert!(refreshed.social_changed);
    assert_eq!(server.take_requests(), [("ann".into(), request(0, None))]);
    assert_eq!(copy(&conn, "ann").len(), 1);

    // Into another one.
    account::link(
        &conn,
        &account("other"),
        "https://test.invalid",
        "key-other",
        CollectionChoice::Combine,
    )
    .unwrap();
    assert_empty(&conn);

    // Signing out someone else's sign-in changes nothing; one's own does.
    refresh_now(&conn, &server);
    let stale = Identity {
        account_id: "me".into(),
        token_key: "key".into(),
    };
    assert!(!account::unlink_if(&conn, &stale).unwrap());
    assert_eq!(count(&conn, "friend_collection"), 1);
    assert!(account::unlink_if(&conn, &me(&conn)).unwrap());
    assert_empty(&conn);
}

#[test]
fn signing_in_again_meanwhile_writes_nothing() {
    let server = FakeServer::new();
    server.befriend("ann", true);
    server.set("ann", 0, 1);

    // While the social state was on its way.
    let conn = signed_in();
    let a = me(&conn);
    let relinking = Meanwhile::new(&server, true, || {
        link_device(&conn, &account("other"));
    });
    let result = refresh(&conn, &relinking, &a);
    assert!(
        matches!(result, Err(sync::Error::AccountChanged)),
        "{result:?}"
    );
    assert_empty(&conn);

    // While a collection was.
    let conn = signed_in();
    let a = me(&conn);
    let signing_out = Meanwhile::new(&server, false, || account::unlink(&conn).unwrap());
    let result = refresh(&conn, &signing_out, &a);
    assert!(matches!(result, Err(sync::Error::SignedOut)), "{result:?}");
    assert_empty(&conn);
    link_device(&conn, &account("me"));
    let relinking = Meanwhile::new(&server, false, || {
        account::link(
            &conn,
            &account("me"),
            "https://test.invalid",
            "new-key",
            CollectionChoice::Combine,
        )
        .unwrap();
    });
    let result = refresh(&conn, &relinking, &a);
    assert!(
        matches!(result, Err(sync::Error::AccountChanged)),
        "{result:?}"
    );
    assert_eq!(count(&conn, "friend_collection"), 0);
}

#[test]
fn an_older_refresh_does_not_undo_a_newer_one() {
    let conn = signed_in();
    let server = FakeServer::new();
    server.befriend("ann", true);
    server.set("ann", 0, 1);
    refresh_now(&conn, &server);
    server.set("ann", 1, 1);

    // This one reads ann's collection; meanwhile she changes it and another
    // refresh gets there first.
    let racing = Meanwhile::new(&server, false, || {
        server.set("ann", 1, 0);
        server.set("ann", 2, 4);
        refresh_now(&conn, &server);
    });
    let refreshed = refresh(&conn, &racing, &me(&conn)).unwrap();
    assert!(refreshed.collections_changed.is_empty(), "{refreshed:?}");
    assert_eq!(copy(&conn, "ann"), server.person("ann").live());
    assert_eq!(cursor(&conn, "ann").0, 4);
}

/// A page that arrives after another refresh found out they stopped sharing
/// doesn't bring the collection back, with or without a copy to begin with.
#[test]
fn a_late_page_does_not_bring_a_deleted_copy_back() {
    for had_copy in [false, true] {
        for again in [false, true] {
            let conn = signed_in();
            let server = FakeServer::new();
            server.befriend("ann", true);
            server.set("ann", 0, 1);
            if had_copy {
                refresh_now(&conn, &server);
                server.with(|s| s.friends.get_mut("ann").unwrap().epoch = ids::new_id());
            }
            let share = |on| server.with(|s| s.friends.get_mut("ann").unwrap().shares = on);
            let racing = Meanwhile::new(&server, false, || {
                if again {
                    // Seen in the social state, and she shares again, but
                    // reading it fails.
                    share(false);
                    refresh_now(&conn, &server);
                    share(true);
                    server.fail_next("ann", ApiError::Offline("lost".into()));
                    refresh(&conn, &server, &me(&conn)).unwrap_err();
                } else {
                    // Only seen when reading it.
                    server.fail_next("ann", refused(ErrorCode::NotFound));
                    refresh_now(&conn, &server);
                }
            });
            let refreshed = refresh(&conn, &racing, &me(&conn)).unwrap();
            assert!(refreshed.collections_changed.is_empty(), "{refreshed:?}");
            assert!(copy(&conn, "ann").is_empty(), "{had_copy} {again}");
            assert_eq!(cursor(&conn, "ann"), (0, None));

            // Sharing it, she's read as usual.
            refresh_now(&conn, &server);
            assert_eq!(copy(&conn, "ann"), server.person("ann").live());
        }
    }
}

/// The other way round: the refusal arrives after a page.
#[test]
fn a_refusal_deletes_what_another_refresh_wrote() {
    let conn = signed_in();
    let server = FakeServer::new();
    server.befriend("ann", true);
    server.set("ann", 0, 1);
    let (_, _, behind) = store_social(&conn, &me(&conn), None, &server.social().unwrap())
        .unwrap()
        .unwrap();
    refresh_now(&conn, &server);
    assert_eq!(copy(&conn, "ann").len(), 1);
    server.fail_next("ann", refused(ErrorCode::NotFound));
    assert!(refresh_collection(&conn, &server, &me(&conn), &behind[0]).unwrap());
    assert!(copy(&conn, "ann").is_empty());
}

#[test]
fn an_older_answer_does_not_replace_a_newer_one() {
    let conn = signed_in();
    let server = FakeServer::new();
    server.befriend("ann", false);
    refresh_now(&conn, &server);

    // While this one's answer is on its way, ann leaves, bob comes, and
    // another refresh gets there first.
    let racing = Meanwhile::new(&server, true, || {
        server.with(|s| s.friends.remove("ann"));
        server.befriend("bob", false);
        refresh_now(&conn, &server);
    });
    refresh(&conn, &racing, &me(&conn)).unwrap();
    let friends = snapshot(&conn).unwrap().unwrap().friends;
    let ids: Vec<_> = friends.iter().map(|f| f.id.as_str()).collect();
    assert_eq!(ids, ["bob"]);
}

#[test]
fn every_refresh_can_be_told_apart() {
    let conn = signed_in();
    let server = FakeServer::new();
    let mut last = None;
    for _ in 0..50 {
        refresh_now(&conn, &server);
        let refresh = last_refresh(&conn).unwrap();
        assert_ne!(refresh, last);
        last = refresh;
    }
}

#[test]
fn an_unauthorized_refresh_signs_out() {
    let dir = std::env::temp_dir().join(format!("scrollrack-friends-{}", ids::new_id()));
    std::fs::create_dir_all(&dir).unwrap();
    let tokens = TokenStore::Files(dir.clone());
    let conn = signed_in();
    tokens.save("key", "token").unwrap();
    let server = FakeServer::new();
    server.befriend("ann", true);
    server.set("ann", 0, 1);
    refresh_signed_in(&conn, &tokens, &me(&conn), &server).unwrap();
    assert_eq!(count(&conn, "friend_collection"), 1);

    server.set("ann", 1, 1);
    server.fail_next("ann", refused(ErrorCode::Unauthorized));
    let result = refresh_signed_in(&conn, &tokens, &me(&conn), &server);
    assert!(
        matches!(&result, Err(sync::Error::Api(e)) if e.code() == Some(ErrorCode::Unauthorized)),
        "{result:?}"
    );
    assert_eq!(account::current(&conn).unwrap(), None);
    assert_empty(&conn);
    assert_eq!(tokens.load("key").unwrap(), None);
    std::fs::remove_dir_all(&dir).unwrap();
}

// ---------------------------------------------------------------------------
// Reading copies

/// Add `friend`, sharing, with `rows` (card, finish, condition, lang,
/// quantity, updated_at) as their copy.
fn put_copy(conn: &Connection, friend: &str, rows: &[(&str, &str, &str, &str, i64, i64)]) {
    conn.execute(
        "INSERT OR IGNORE INTO friends (id, username, since, shared_version, shared_epoch,
                                        collection_synced_at)
         VALUES (?1, ?2, 1, 1, 'e', 1)",
        params![friend, format!("user_{friend}")],
    )
    .unwrap();
    for (card, finish, condition, lang, quantity, updated_at) in rows {
        conn.execute(
            "INSERT INTO friend_collection (friend_id, card_id, finish, condition, lang,
                                            oracle_id, quantity, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5,
                     coalesce((SELECT oracle_id FROM cards WHERE id = ?2), 'gone'), ?6, ?7)",
            params![friend, card, finish, condition, lang, quantity, updated_at],
        )
        .unwrap();
    }
}

/// The same rows, in the user's own collection.
fn put_own(conn: &Connection, rows: &[(&str, &str, &str, &str, i64, i64)]) {
    for (card, finish, condition, lang, quantity, updated_at) in rows {
        conn.execute(
            "INSERT INTO collection_cards (id, card_id, oracle_id, finish, condition, lang,
                                           quantity, created_at, updated_at)
             VALUES (?1, ?2, coalesce((SELECT oracle_id FROM cards WHERE id = ?2), 'gone'),
                     ?3, ?4, ?5, ?6, 1, ?7)",
            params![
                ids::new_id(),
                card,
                finish,
                condition,
                lang,
                quantity,
                updated_at
            ],
        )
        .unwrap();
    }
}

const ROWS: &[(&str, &str, &str, &str, i64, i64)] = &[
    ("bolt-m10", "nonfoil", "nm", "en", 4, 10),
    ("bolt-m10", "nonfoil", "lp", "en", 1, 11),
    ("bolt-m10", "foil", "nm", "de", 1, 12),
    ("bolt-2xm", "foil", "nm", "en", 1, 13),
    ("guide", "nonfoil", "nm", "en", 1, 14),
    ("cs", "nonfoil", "nm", "en", 2, 15),
    ("elf", "nonfoil", "nm", "en", 1, 16),
    ("mountain", "nonfoil", "nm", "en", 10, 17),
    // Left the catalog: only a blank query shows it.
    ("gone-card", "nonfoil", "nm", "en", 3, 18),
    // A key from a newer version: never listed.
    ("guide", "shiny", "nm", "en", 1, 19),
];

#[test]
fn a_copy_lists_like_the_collection() {
    let conn = crate::decks::tests::catalog();
    put_own(&conn, ROWS);
    put_copy(&conn, "ann", ROWS);
    put_copy(&conn, "bob", &[("guide", "nonfoil", "nm", "en", 7, 1)]);
    // What may differ: the row id, and nothing else.
    let shown = |page: CollectionPage| {
        let total = page.total;
        let entries: Vec<_> = (page.entries.into_iter())
            .map(|e| CollectionEntry {
                id: String::new(),
                ..e
            })
            .collect();
        (entries, total)
    };
    for query in [
        "",
        "t:instant",
        "lightning",
        "c:r -t:land",
        "t:creature or e:2xm",
    ] {
        for sort in [Sort::Name, Sort::Updated, Sort::Value, Sort::Set] {
            for (limit, offset) in [(200, 0), (3, 2), (2, 7), (0, 0)] {
                let opts = ListOptions {
                    query: query.into(),
                    sort,
                    limit,
                    offset,
                    ..ListOptions::default()
                };
                let own = collection::list(&conn, &opts).unwrap();
                let theirs = collection(&conn, "ann", &opts).unwrap();
                assert_eq!(shown(theirs), shown(own), "{opts:?}");
            }
        }
    }

    let all = collection(&conn, "ann", &ListOptions::default()).unwrap();
    assert_eq!(all.total, 9);
    let ids: Vec<_> = all.entries.iter().map(|e| e.id.as_str()).collect();
    assert!(ids.contains(&"bolt-m10/foil/nm/de"), "{ids:?}");
    assert_eq!(all.entries[0].updated_at, 15, "the server's time");
    assert!(matches!(
        collection(
            &conn,
            "ann",
            &ListOptions {
                query: "function:removal".into(),
                ..Default::default()
            }
        ),
        Err(collection::Error::Search(_))
    ));
    assert_eq!(
        collection(&conn, "nobody", &ListOptions::default())
            .unwrap()
            .total,
        0
    );
}

#[test]
fn copy_stats_match_the_collection() {
    let conn = crate::decks::tests::catalog();
    assert_eq!(collection_stats(&conn, "ann").unwrap(), Stats::default());
    put_own(&conn, ROWS);
    put_copy(&conn, "ann", ROWS);
    put_copy(&conn, "bob", &[("guide", "nonfoil", "nm", "en", 7, 1)]);
    assert_eq!(
        collection_stats(&conn, "ann").unwrap(),
        collection::stats(&conn).unwrap()
    );
    let bob = collection_stats(&conn, "bob").unwrap();
    assert_eq!((bob.cards, bob.printings, bob.copies), (1, 1, 7));
    // Friends' cards never count as the user's own.
    collection::add(&conn, &Slot::new("krenko"), 1).unwrap();
    assert_eq!(collection_stats(&conn, "ann").unwrap().copies, 25);
    assert_eq!(collection::stats(&conn).unwrap().copies, 26);
}

#[test]
fn a_friends_group_lists_like_the_collection() {
    let conn = crate::decks::tests::catalog();
    put_own(&conn, ROWS);
    put_copy(&conn, "ann", &[]);
    conn.execute_batch(
        "INSERT INTO friend_groups VALUES ('ann', 'g', 'Binder', 'owned', 1, 1),
                                          ('ann', 'h', 'New kind', 'borrowed', 1, 1);
         INSERT INTO friend_group_cards
             SELECT 'ann', 'g', card_id, finish, condition, lang, oracle_id, quantity, updated_at
             FROM collection_cards;
         INSERT INTO friend_group_cards
             VALUES ('ann', 'h', 'guide', 'nonfoil', 'nm', 'en', 'o-guide', 7, 1);",
    )
    .unwrap();
    // The unknown finish isn't counted, nor the unknown kind of group shown.
    assert_eq!(groups_copy(&conn, "ann"), [("Binder".to_string(), 24)]);
    let opts = ListOptions {
        query: "t:instant".into(),
        limit: 2,
        offset: 1,
        ..Default::default()
    };
    let cards = |page: CollectionPage| -> Vec<_> {
        (page.entries.into_iter())
            .map(|e| (e.slot(), e.quantity))
            .collect()
    };
    let own = collection::list(&conn, &opts).unwrap();
    let theirs = group_cards(&conn, "ann", "g", &opts).unwrap();
    assert_eq!(theirs.total, own.total);
    assert_eq!(cards(theirs), cards(own));
    assert_eq!(
        group_stats(&conn, "ann", "g").unwrap(),
        collection::stats(&conn).unwrap()
    );
    assert_eq!(group_stats(&conn, "bob", "g").unwrap(), Stats::default());
    assert_eq!(collection_stats(&conn, "ann").unwrap(), Stats::default());
}

#[test]
fn owners_with_most_copies_first() {
    let conn = crate::decks::tests::catalog();
    put_copy(
        &conn,
        "zed",
        &[
            ("bolt-m10", "nonfoil", "nm", "en", 2, 1),
            ("bolt-2xm", "foil", "lp", "ja", 2, 1),
        ],
    );
    put_copy(&conn, "amy", &[("bolt-m10", "nonfoil", "nm", "en", 1, 1)]);
    put_copy(&conn, "bea", &[("bolt-2xm", "nonfoil", "nm", "en", 4, 1)]);
    put_copy(&conn, "cal", &[("guide", "nonfoil", "nm", "en", 9, 1)]);
    let found: Vec<_> = owners(&conn, "o-bolt")
        .unwrap()
        .into_iter()
        .map(|o| (o.username, o.copies))
        .collect();
    assert_eq!(
        found,
        [
            ("user_bea".to_string(), 4),
            ("user_zed".to_string(), 4),
            ("user_amy".to_string(), 1)
        ]
    );
    assert!(owners(&conn, "o-nothing").unwrap().is_empty());
    let own = crate::collection::owned_counts(&conn, &["o-bolt"]).unwrap();
    assert!(own.is_empty(), "friends' cards aren't the user's");
}

#[test]
fn friends_cards_keep_out_of_the_collection() {
    let conn = signed_in();
    let server = FakeServer::new();
    server.befriend("ann", true);
    server.set("ann", 0, 3);
    refresh_now(&conn, &server);
    assert_eq!(count(&conn, "collection_cards"), 0);
    assert!(!crate::sync::engine::has_local_changes(&conn).unwrap());
    let theirs = collection(&conn, "ann", &ListOptions::default()).unwrap();
    assert_eq!(theirs.entries[0].quantity, 3);
    assert_eq!(theirs.entries[0].finish, Finish::Nonfoil);
    assert_eq!(theirs.entries[0].condition, Condition::NearMint);
}
