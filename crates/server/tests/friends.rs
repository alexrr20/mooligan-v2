//! Usernames, friend requests, blocks and friends' collections, over HTTP on
//! a real database.

mod common;

use std::collections::BTreeMap;
use std::sync::Barrier;
use std::thread;

use common::{Call, Server, batch, copies, deck, group, in_group, new_id};
use scrollrack_core::sync::protocol::{
    Account, Changes, ErrorCode, FriendCollectionPage, FriendCollectionRequest, MAX_BLOCKS,
    MAX_FRIENDS, MAX_OUTGOING_REQUESTS, Profile, ProfileUpdate, RequestOutcome, Social,
    SyncRequest, SyncResponse, Visibility,
};
use scrollrack_core::sync::{ApiError, Client, Transport};
use serde_json::json;
use uuid::Uuid;

fn code<T: std::fmt::Debug>(result: Result<T, ApiError>) -> ErrorCode {
    result
        .unwrap_err()
        .code()
        .expect("an error from the server")
}

/// The code and the message, which some refusals must not vary.
fn refusal<T: std::fmt::Debug>(result: Result<T, ApiError>) -> (ErrorCode, String) {
    match result.unwrap_err() {
        ApiError::Server(body) => (body.code, body.message),
        e => panic!("{e}"),
    }
}

fn name(username: &str) -> ProfileUpdate {
    ProfileUpdate {
        username: Some(username.into()),
        ..ProfileUpdate::default()
    }
}

fn share(client: &Client, visibility: Visibility) -> Profile {
    let update = ProfileUpdate {
        collection_visibility: Some(visibility),
        ..ProfileUpdate::default()
    };
    client.update_profile(&update).unwrap()
}

fn push(client: &Client, changes: Changes) -> SyncResponse {
    client
        .sync(&SyncRequest {
            cursor: 0,
            batch: Some(batch(changes)),
            epoch: None,
        })
        .unwrap()
}

fn add_cards(client: &Client, cards: &[(&str, i64)]) -> SyncResponse {
    push(
        client,
        Changes {
            collection: cards.iter().map(|(id, n)| copies(id, *n)).collect(),
            ..Default::default()
        },
    )
}

fn read(
    client: &Client,
    friend: &Account,
    cursor: i64,
    epoch: Option<&str>,
) -> Result<FriendCollectionPage, ApiError> {
    let request = FriendCollectionRequest {
        cursor,
        epoch: epoch.map(Into::into),
    };
    client.friend_collection(&friend.id, &request)
}

/// Ids and usernames, in order.
fn people<'a>(list: impl IntoIterator<Item = (&'a String, &'a String)>) -> Vec<(String, String)> {
    list.into_iter()
        .map(|(id, name)| (id.clone(), name.clone()))
        .collect()
}

fn friends_of(social: &Social) -> Vec<(String, String)> {
    people(social.friends.iter().map(|f| (&f.id, &f.username)))
}

fn incoming_of(social: &Social) -> Vec<(String, String)> {
    people(social.incoming.iter().map(|r| (&r.id, &r.username)))
}

fn outgoing_of(social: &Social) -> Vec<(String, String)> {
    people(social.outgoing.iter().map(|r| (&r.id, &r.username)))
}

fn blocked_of(social: &Social) -> Vec<(String, String)> {
    people(social.blocked.iter().map(|b| (&b.id, &b.username)))
}

fn me(account: &Account, username: &str) -> Vec<(String, String)> {
    vec![(account.id.clone(), username.to_string())]
}

/// Run SQL with `$1` bound to an account id.
fn sql_for(server: &Server, sql: &'static str, id: &str) -> u64 {
    let id: Uuid = id.parse().unwrap();
    server.block_on(async {
        let mut conn = server.connect().await;
        sqlx::query(sql)
            .bind(id)
            .execute(&mut conn)
            .await
            .unwrap()
            .rows_affected()
    })
}

/// Rows of the friends' tables that mention the account.
fn social_rows(server: &Server, id: &str) -> u64 {
    let id: Uuid = id.parse().unwrap();
    server.block_on(async {
        let mut conn = server.connect().await;
        let n: i64 = sqlx::query_scalar(
            "SELECT (SELECT count(*) FROM friend_requests WHERE $1 IN (sender_id, recipient_id))
                  + (SELECT count(*) FROM friendships WHERE $1 IN (user_id, friend_id))
                  + (SELECT count(*) FROM blocks WHERE $1 IN (blocker_id, blocked_id))",
        )
        .bind(id)
        .fetch_one(&mut conn)
        .await
        .unwrap();
        n.unsigned_abs()
    })
}

/// `count` accounts with usernames, made behind the server's back, for tests
/// of limits: `seed_<prefix>_<n>`.
fn seed_accounts(server: &Server, prefix: &str, count: i64) {
    let prefix = prefix.to_string();
    server.block_on(async {
        let mut conn = server.connect().await;
        sqlx::query(
            "INSERT INTO users (id, email, username)
             SELECT gen_random_uuid(), 'seed_' || $1 || '_' || i || '@x.test', 'seed_' || $1 || '_' || i
             FROM generate_series(1, $2) i",
        )
        .bind(prefix)
        .bind(count)
        .execute(&mut conn)
        .await
        .unwrap();
    });
}

#[test]
#[ignore = "needs Postgres: tools/test-server.sh"]
fn usernames_are_normalized_unique_and_kept() {
    let server = Server::start();
    let (ann, _) = server.sign_in("ann@x.test");
    let (bob, _) = server.sign_in("bob@x.test");
    assert_eq!(ann.social().unwrap().profile, Profile::default());

    let profile = ann.update_profile(&name("  Ann_1 ")).unwrap();
    assert_eq!(profile.username.as_deref(), Some("ann_1"));
    assert_eq!(profile.collection_visibility, Visibility::Private);
    assert_eq!(ann.social().unwrap().profile, profile);
    // Taken, in any case.
    assert_eq!(
        code(bob.update_profile(&name("ANN_1"))),
        ErrorCode::UsernameTaken
    );
    // One's own again is fine.
    assert_eq!(ann.update_profile(&name("ann_1")).unwrap(), profile);
    for bad in ["", "ab", "9lives", "_ann", "ann-o", "anné", &"a".repeat(21)] {
        assert_eq!(
            code(ann.update_profile(&name(bad))),
            ErrorCode::InvalidUsername,
            "{bad:?}"
        );
    }
    assert_eq!(ann.social().unwrap().profile, profile);

    // Changed, the old one is free.
    ann.update_profile(&name("annie")).unwrap();
    let profile = bob.update_profile(&name("Ann_1")).unwrap();
    assert_eq!(profile.username.as_deref(), Some("ann_1"));

    // Never removed: null and absent change nothing.
    let (token, _) = server.sign_in_for_token("ann@x.test");
    for body in [json!({ "username": null }), json!({})] {
        let mut call = Call::post("/v1/profile", body);
        call.method = "PUT";
        call.token = Some(token.clone());
        let reply = call.send(&server);
        assert_eq!(reply.status, 200, "{}", reply.text);
        let profile: Profile = serde_json::from_str(&reply.text).unwrap();
        assert_eq!(profile.username.as_deref(), Some("annie"));
    }

    // Visibility alone, and one this server doesn't know.
    assert_eq!(
        share(&ann, Visibility::Friends).username.as_deref(),
        Some("annie")
    );
    let update = ProfileUpdate {
        collection_visibility: Some(Visibility::Unknown),
        ..ProfileUpdate::default()
    };
    assert_eq!(code(ann.update_profile(&update)), ErrorCode::Invalid);
    assert_eq!(
        ann.social().unwrap().profile.collection_visibility,
        Visibility::Friends
    );

    // Requests need a username of one's own.
    let (carl, _) = server.sign_in("carl@x.test");
    assert_eq!(
        code(carl.send_friend_request("annie")),
        ErrorCode::UsernameRequired
    );
}

#[test]
#[ignore = "needs Postgres: tools/test-server.sh"]
fn requests_are_answered_and_retries_are_harmless() {
    let server = Server::start();
    let (ann, ann_account) = server.person("ann");
    let (bob, bob_account) = server.person("bob");
    let (_carl, carl_account) = server.person("carl");

    assert_eq!(code(ann.send_friend_request("nobody")), ErrorCode::NotFound);
    assert_eq!(
        code(ann.send_friend_request("no way")),
        ErrorCode::InvalidUsername
    );
    assert_eq!(code(ann.send_friend_request("ANN")), ErrorCode::Invalid);

    // Sent, twice; then declined, twice.
    for _ in 0..2 {
        assert_eq!(
            ann.send_friend_request(" BOB ").unwrap(),
            RequestOutcome::Sent
        );
    }
    let social = ann.social().unwrap();
    assert_eq!(outgoing_of(&social), me(&bob_account, "bob"));
    assert!(social.incoming.is_empty() && social.friends.is_empty());
    let social = bob.social().unwrap();
    assert_eq!(incoming_of(&social), me(&ann_account, "ann"));
    assert!(social.incoming[0].created_at > 0);
    for _ in 0..2 {
        bob.delete_friend_request(&ann_account.id).unwrap();
    }
    assert!(bob.social().unwrap().incoming.is_empty());
    assert!(ann.social().unwrap().outgoing.is_empty());

    // Cancelled by the sender.
    ann.send_friend_request("bob").unwrap();
    ann.delete_friend_request(&bob_account.id).unwrap();
    assert!(bob.social().unwrap().incoming.is_empty());

    // Accepted, twice.
    ann.send_friend_request("bob").unwrap();
    for _ in 0..2 {
        bob.accept_friend_request(&ann_account.id).unwrap();
    }
    let (ann_social, bob_social) = (ann.social().unwrap(), bob.social().unwrap());
    assert_eq!(friends_of(&ann_social), me(&bob_account, "bob"));
    assert_eq!(friends_of(&bob_social), me(&ann_account, "ann"));
    assert_eq!(ann_social.friends[0].since, bob_social.friends[0].since);
    assert!(ann_social.friends[0].since > 0);
    assert_eq!(ann_social.friends[0].collection, None);
    assert!(ann_social.outgoing.is_empty() && bob_social.incoming.is_empty());
    for (from, to) in [(&ann, "bob"), (&bob, "ann")] {
        assert_eq!(
            from.send_friend_request(to).unwrap(),
            RequestOutcome::AlreadyFriends
        );
    }

    // Nothing to accept.
    assert_eq!(
        code(ann.accept_friend_request(&carl_account.id)),
        ErrorCode::NotFound
    );
    assert_eq!(
        code(ann.accept_friend_request(&new_id())),
        ErrorCode::NotFound
    );

    // Removed, twice.
    for _ in 0..2 {
        ann.remove_friend(&bob_account.id).unwrap();
    }
    assert!(ann.social().unwrap().friends.is_empty());
    assert!(bob.social().unwrap().friends.is_empty());

    // Ids that can't be any, which the client wouldn't send.
    let (token, _) = server.sign_in_for_token("ann@x.test");
    for (method, path) in [
        ("POST", "/v1/friends/requests/x/accept"),
        ("DELETE", "/v1/friends/requests/x"),
        ("DELETE", "/v1/friends/x"),
        ("PUT", "/v1/blocks/x"),
        ("DELETE", "/v1/blocks/x"),
    ] {
        let mut call = Call::new(method, path);
        call.token = Some(token.clone());
        assert_eq!(call.send(&server).error(), ErrorCode::NotFound, "{path}");
    }
}

#[test]
#[ignore = "needs Postgres: tools/test-server.sh"]
fn asking_each_other_makes_friends() {
    let server = Server::start();
    let (ann, ann_account) = server.person("ann");
    let (bob, bob_account) = server.person("bob");
    assert_eq!(
        ann.send_friend_request("bob").unwrap(),
        RequestOutcome::Sent
    );
    assert_eq!(
        bob.send_friend_request("ann").unwrap(),
        RequestOutcome::Friends
    );
    let (ann_social, bob_social) = (ann.social().unwrap(), bob.social().unwrap());
    assert_eq!(friends_of(&ann_social), me(&bob_account, "bob"));
    assert_eq!(friends_of(&bob_social), me(&ann_account, "ann"));
    for social in [ann_social, bob_social] {
        assert!(social.incoming.is_empty() && social.outgoing.is_empty());
    }
}

#[test]
#[ignore = "needs Postgres: tools/test-server.sh"]
fn blocked_people_are_not_told() {
    let server = Server::start();
    let (ann, ann_account) = server.person("ann");
    let (bob, bob_account) = server.person("bob");

    // Blocking drops the request.
    bob.send_friend_request("ann").unwrap();
    ann.block(&bob_account.id).unwrap();
    let social = ann.social().unwrap();
    assert!(social.incoming.is_empty());
    assert_eq!(blocked_of(&social), me(&bob_account, "bob"));
    assert!(social.blocked[0].created_at > 0);
    assert!(bob.social().unwrap().outgoing.is_empty());

    // Their new request looks sent to them, and ann never sees it.
    assert_eq!(
        bob.send_friend_request("ann").unwrap(),
        RequestOutcome::Sent
    );
    assert_eq!(outgoing_of(&bob.social().unwrap()), me(&ann_account, "ann"));
    assert!(ann.social().unwrap().incoming.is_empty());
    assert_eq!(
        code(ann.accept_friend_request(&bob_account.id)),
        ErrorCode::NotFound
    );
    // She can't ask them.
    assert_eq!(code(ann.send_friend_request("bob")), ErrorCode::Blocked);

    // Unblocking doesn't bring the hidden request up.
    for _ in 0..2 {
        ann.unblock(&bob_account.id).unwrap();
    }
    let social = ann.social().unwrap();
    assert!(social.blocked.is_empty() && social.incoming.is_empty());
    assert!(bob.social().unwrap().outgoing.is_empty());

    // A late retry leaves a request sent since alone.
    bob.send_friend_request("ann").unwrap();
    ann.unblock(&bob_account.id).unwrap();
    assert_eq!(incoming_of(&ann.social().unwrap()), me(&bob_account, "bob"));
    ann.delete_friend_request(&bob_account.id).unwrap();

    // Blocking ends a friendship, and blocking again changes nothing.
    ann.send_friend_request("bob").unwrap();
    bob.accept_friend_request(&ann_account.id).unwrap();
    for _ in 0..2 {
        bob.block(&ann_account.id).unwrap();
    }
    assert!(ann.social().unwrap().friends.is_empty());
    let social = bob.social().unwrap();
    assert!(social.friends.is_empty());
    assert_eq!(blocked_of(&social), me(&ann_account, "ann"));

    assert_eq!(code(ann.block(&ann_account.id)), ErrorCode::Invalid);
    assert_eq!(code(ann.block(&new_id())), ErrorCode::NotFound);
    // Unblocking someone not blocked is harmless.
    ann.unblock(&new_id()).unwrap();
}

/// Only a friend who shares can read; every other case is the same refusal.
#[test]
#[ignore = "needs Postgres: tools/test-server.sh"]
fn only_friends_read_a_shared_collection() {
    let server = Server::start();
    let (ann, ann_account) = server.person("ann");
    let (bob, bob_account) = server.person("bob");
    let (carl, _) = server.person("carl");
    let card = new_id();
    let deck_id = new_id();
    push(
        &ann,
        Changes {
            decks: vec![deck(&deck_id, "Burn")],
            collection: vec![copies(&card, 3)],
            ..Default::default()
        },
    );
    let refused = || (ErrorCode::NotFound, "no such collection".to_string());
    let check_refused = |why: &str| {
        assert_eq!(
            refusal(read(&bob, &ann_account, 0, None)),
            refused(),
            "{why}"
        );
        let social = bob.social().unwrap();
        assert!(
            social.friends.iter().all(|f| f.collection.is_none()),
            "{why}"
        );
    };

    check_refused("strangers");
    let nobody = Account {
        id: new_id(),
        ..ann_account.clone()
    };
    assert_eq!(refusal(read(&bob, &nobody, 0, None)), refused());
    let (token, _) = server.sign_in_for_token("bob@x.test");
    let mut call = Call::post("/v1/friends/x/collection", json!({ "cursor": 0 }));
    call.token = Some(token);
    let reply = call.send(&server);
    assert_eq!(reply.error(), ErrorCode::NotFound);
    assert!(reply.text.contains("no such collection"), "{}", reply.text);

    share(&ann, Visibility::Friends);
    check_refused("strangers, though she shares");
    ann.send_friend_request("bob").unwrap();
    check_refused("a request she sent");
    ann.delete_friend_request(&bob_account.id).unwrap();
    bob.send_friend_request("ann").unwrap();
    check_refused("a request he sent");

    share(&ann, Visibility::Private);
    ann.accept_friend_request(&bob_account.id).unwrap();
    check_refused("friends, but private");

    share(&ann, Visibility::Friends);
    let page = read(&bob, &ann_account, 0, None).unwrap();
    // Only the collection (and its groups): no decks, no email.
    assert_eq!(page.collection.len(), 1);
    assert_eq!(page.collection[0].card_id, card);
    assert_eq!(page.collection[0].quantity, 3);
    assert!(!page.more);
    let text = serde_json::to_string(&page).unwrap();
    assert!(
        !text.contains("ann@x.test") && !text.contains(&deck_id),
        "{text}"
    );
    let social = bob.social().unwrap();
    let shared = social.friends[0].collection.clone().unwrap();
    assert_eq!((shared.version, &shared.epoch), (page.cursor, &page.epoch));
    // Bob shares nothing, and nobody else reads ann's.
    assert_eq!(ann.social().unwrap().friends[0].collection, None);
    assert_eq!(refusal(read(&ann, &bob_account, 0, None)), refused());
    assert_eq!(refusal(read(&carl, &ann_account, 0, None)), refused());
    assert_eq!(refusal(read(&ann, &ann_account, 0, None)), refused());
    let text = serde_json::to_string(&social).unwrap();
    assert!(!text.contains("@x.test"), "{text}");

    share(&ann, Visibility::Private);
    check_refused("private again");
    share(&ann, Visibility::Friends);
    read(&bob, &ann_account, 0, None).unwrap();

    bob.remove_friend(&ann_account.id).unwrap();
    check_refused("no longer friends");

    ann.send_friend_request("bob").unwrap();
    bob.accept_friend_request(&ann_account.id).unwrap();
    read(&bob, &ann_account, 0, None).unwrap();
    ann.block(&bob_account.id).unwrap();
    check_refused("blocked");
}

#[test]
#[ignore = "needs Postgres: tools/test-server.sh"]
fn a_friends_collection_is_read_in_pages() {
    let server = Server::with_page_rows(3);
    let (ann, ann_account) = server.person("ann");
    let (bob, bob_account) = server.person("bob");
    ann.send_friend_request("bob").unwrap();
    bob.accept_friend_request(&ann_account.id).unwrap();
    share(&ann, Visibility::Friends);
    let shared = || bob.social().unwrap().friends[0].collection.clone().unwrap();
    assert_eq!(shared().version, 0);

    let ids: Vec<String> = (0..7).map(|_| new_id()).collect();
    let cards: Vec<(&str, i64)> = ids.iter().map(|id| (id.as_str(), 2)).collect();
    add_cards(&ann, &cards);
    // A deck in between: its version is skipped.
    push(
        &ann,
        Changes {
            decks: vec![deck(&new_id(), "Burn")],
            ..Default::default()
        },
    );
    let own = add_cards(&ann, &[(&ids[0], -2)]);
    assert_eq!(shared().version, 9);
    assert_eq!(shared().epoch, own.epoch);

    let (mut cursor, mut pages) = (0, Vec::new());
    let mut got = BTreeMap::new();
    let mut epoch: Option<String> = None;
    loop {
        let page = read(&bob, &ann_account, cursor, epoch.as_deref()).unwrap();
        assert!(page.collection.len() <= 3);
        assert!(page.cursor > cursor || page.collection.is_empty());
        for row in &page.collection {
            got.insert(row.card_id.clone(), row.quantity);
        }
        pages.push(page.collection.len());
        (cursor, epoch) = (page.cursor, Some(page.epoch));
        if !page.more {
            break;
        }
    }
    assert_eq!(pages, [3, 3, 1]);
    assert_eq!(cursor, 9);
    // The emptied entry comes as quantity 0.
    assert_eq!(got.len(), 7);
    assert_eq!(got[&ids[0]], 0);
    assert!(ids[1..].iter().all(|id| got[id] == 2));

    // Up to date: nothing more. Then a new change, as Social says.
    let page = read(&bob, &ann_account, cursor, epoch.as_deref()).unwrap();
    assert!(page.collection.is_empty() && !page.more);
    assert_eq!(page.cursor, cursor);
    add_cards(&ann, &[(&ids[0], 1)]);
    assert_eq!(shared().version, 10);
    let page = read(&bob, &ann_account, cursor, epoch.as_deref()).unwrap();
    assert_eq!(page.collection.len(), 1);
    assert_eq!((page.cursor, page.collection[0].quantity), (10, 1));
    // Without an epoch is fine too.
    read(&bob, &ann_account, 10, None).unwrap();

    // Out-of-date or impossible cursors, which leave ann's epoch alone.
    let before = ann
        .sync(&SyncRequest {
            cursor: 0,
            batch: None,
            epoch: None,
        })
        .unwrap()
        .epoch;
    let stale = format!("{}:{}", new_id(), new_id());
    assert_eq!(
        code(read(&bob, &ann_account, 5, Some(&stale))),
        ErrorCode::Resync
    );
    for ahead in [11, 1_000_000] {
        assert_eq!(
            code(read(&bob, &ann_account, ahead, epoch.as_deref())),
            ErrorCode::Resync
        );
    }
    assert_eq!(code(read(&bob, &ann_account, -1, None)), ErrorCode::Invalid);
    let after = ann
        .sync(&SyncRequest {
            cursor: 10,
            batch: None,
            epoch: Some(before.clone()),
        })
        .unwrap()
        .epoch;
    assert_eq!(after, before);
    assert_eq!(shared().epoch, before);
    // Bob's own account is no friend of his.
    assert_eq!(code(read(&bob, &bob_account, 0, None)), ErrorCode::NotFound);
}

/// Groups are read with the collection, under the same rules, and change its
/// version.
#[test]
#[ignore = "needs Postgres: tools/test-server.sh"]
fn a_shared_collection_comes_with_its_groups() {
    let server = Server::with_page_rows(2);
    let (ann, ann_account) = server.person("ann");
    let (bob, bob_account) = server.person("bob");
    ann.send_friend_request("bob").unwrap();
    bob.accept_friend_request(&ann_account.id).unwrap();
    let (card, wanted) = (new_id(), new_id());
    let (binder, wish) = (new_id(), new_id());
    let deck_id = new_id();
    let mut wishlist = group(&wish, "Wishlist");
    wishlist.kind = "wanted".into();
    push(
        &ann,
        Changes {
            decks: vec![deck(&deck_id, "Burn")],
            collection: vec![copies(&card, 3)],
            groups: vec![group(&binder, "Binder"), wishlist],
            group_cards: vec![in_group(&binder, &card, 2), in_group(&wish, &wanted, 1)],
            ..Default::default()
        },
    );
    assert_eq!(code(read(&bob, &ann_account, 0, None)), ErrorCode::NotFound);

    share(&ann, Visibility::Friends);
    let shared = || bob.social().unwrap().friends[0].collection.clone().unwrap();
    let read_from = |mut cursor: i64| {
        let mut all = FriendCollectionPage::default();
        loop {
            let page = read(&bob, &ann_account, cursor, None).unwrap();
            let rows = page.collection.len() + page.groups.len() + page.group_cards.len();
            assert!(rows <= 2, "{page:?}");
            cursor = page.cursor;
            all.collection.extend(page.collection);
            all.groups.extend(page.groups);
            all.group_cards.extend(page.group_cards);
            if !page.more {
                all.cursor = cursor;
                return all;
            }
        }
    };
    let all = read_from(0);
    assert_eq!(all.cursor, shared().version);
    assert_eq!(all.collection.len(), 1);
    let groups: Vec<_> = (all.groups.iter())
        .map(|g| (g.id.as_str(), g.name.as_str(), g.kind.as_str(), g.deleted))
        .collect();
    assert_eq!(
        groups,
        [
            (binder.as_str(), "Binder", "owned", false),
            (wish.as_str(), "Wishlist", "wanted", false)
        ]
    );
    let cards: Vec<_> = (all.group_cards.iter())
        .map(|c| (c.group_id.as_str(), c.card_id.as_str(), c.quantity))
        .collect();
    assert_eq!(
        cards,
        [
            (binder.as_str(), card.as_str(), 2),
            (wish.as_str(), wanted.as_str(), 1)
        ]
    );
    let text = serde_json::to_string(&all).unwrap();
    assert!(!text.contains(&deck_id), "{text}");

    // Decks don't make it look changed; groups and their cards do.
    push(
        &ann,
        Changes {
            decks: vec![deck(&new_id(), "Elves")],
            ..Default::default()
        },
    );
    assert_eq!(shared().version, all.cursor);
    push(
        &ann,
        Changes {
            group_cards: vec![in_group(&wish, &wanted, 0)],
            ..Default::default()
        },
    );
    let emptied = read_from(all.cursor);
    assert_eq!(emptied.cursor, shared().version);
    assert!(emptied.cursor > all.cursor);
    assert_eq!(emptied.group_cards[0].quantity, 0);
    let mut deleted = group(&binder, "Binder");
    deleted.deleted = true;
    push(
        &ann,
        Changes {
            groups: vec![deleted],
            ..Default::default()
        },
    );
    let after = read_from(emptied.cursor);
    assert_eq!(after.cursor, shared().version);
    assert!(after.groups[0].deleted && after.groups[0].name.is_empty());
    assert!(after.collection.is_empty() && after.group_cards.is_empty());

    share(&ann, Visibility::Private);
    assert_eq!(code(read(&bob, &ann_account, 0, None)), ErrorCode::NotFound);
    assert_eq!(code(read(&ann, &bob_account, 0, None)), ErrorCode::NotFound);
}

#[test]
#[ignore = "needs Postgres: tools/test-server.sh"]
fn friends_requests_and_blocks_are_limited() {
    let server = Server::start();
    let (ann, ann_account) = server.person("ann");
    let (bob, bob_account) = server.person("bob");
    let (carl, _) = server.person("carl");
    let (_dave, dave_account) = server.person("dave");

    // Unanswered requests.
    seed_accounts(&server, "out", MAX_OUTGOING_REQUESTS);
    sql_for(
        &server,
        "INSERT INTO friend_requests (sender_id, recipient_id)
         SELECT $1, id FROM users WHERE username LIKE 'seed_out_%'",
        &ann_account.id,
    );
    let (code_, message) = refusal(ann.send_friend_request("bob"));
    assert_eq!(code_, ErrorCode::FriendLimit);
    assert!(message.contains("requests"), "{message}");
    // One she sent already is fine.
    assert_eq!(
        ann.send_friend_request("seed_out_1").unwrap(),
        RequestOutcome::Sent
    );
    sql_for(
        &server,
        "DELETE FROM friend_requests WHERE sender_id = $1",
        &ann_account.id,
    );

    // Friends, on either side.
    seed_accounts(&server, "friend", MAX_FRIENDS);
    sql_for(
        &server,
        "INSERT INTO friendships (user_id, friend_id)
         SELECT $1, id FROM users WHERE username LIKE 'seed_friend_%'
         UNION ALL SELECT id, $1 FROM users WHERE username LIKE 'seed_friend_%'",
        &ann_account.id,
    );
    assert_eq!(ann.social().unwrap().friends.len() as i64, MAX_FRIENDS);
    bob.send_friend_request("ann").unwrap();
    let (code_, message) = refusal(ann.accept_friend_request(&bob_account.id));
    assert_eq!(code_, ErrorCode::FriendLimit);
    assert_eq!(message, "you have too many friends");
    assert_eq!(code(ann.send_friend_request("bob")), ErrorCode::FriendLimit);
    // Asking is fine; the answer isn't.
    assert_eq!(
        ann.send_friend_request("carl").unwrap(),
        RequestOutcome::Sent
    );
    let (code_, message) = refusal(carl.send_friend_request("ann"));
    assert_eq!(code_, ErrorCode::FriendLimit);
    assert_eq!(message, "they have too many friends");
    // The requests are still there.
    assert_eq!(ann.social().unwrap().incoming.len(), 1);
    assert_eq!(ann.social().unwrap().outgoing.len(), 1);

    // Blocks.
    seed_accounts(&server, "block", MAX_BLOCKS);
    sql_for(
        &server,
        "INSERT INTO blocks (blocker_id, blocked_id)
         SELECT $1, id FROM users WHERE username LIKE 'seed_block_%'",
        &ann_account.id,
    );
    let (code_, message) = refusal(ann.block(&dave_account.id));
    assert_eq!(code_, ErrorCode::FriendLimit);
    assert!(message.contains("block"), "{message}");
    // Blocking someone blocked already is fine.
    let blocked = ann.social().unwrap().blocked[0].id.clone();
    ann.block(&blocked).unwrap();
}

#[test]
#[ignore = "needs Postgres: tools/test-server.sh"]
fn requests_are_rate_limited() {
    let server = Server::start();
    let (ann, _) = server.person("ann");
    server.person("bob");
    // Names nobody has count too.
    for i in 0..100 {
        assert_eq!(
            code(ann.send_friend_request(&format!("nobody{i}"))),
            ErrorCode::NotFound
        );
    }
    assert_eq!(code(ann.send_friend_request("bob")), ErrorCode::RateLimited);
}

/// Two people asking each other at the same moment become friends once.
#[test]
#[ignore = "needs Postgres: tools/test-server.sh"]
fn asking_each_other_at_once_makes_friends_once() {
    const PAIRS: usize = 20;
    let server = Server::start();
    let pairs: Vec<_> = (0..PAIRS)
        .map(|i| {
            (
                server.person(&format!("alice{i}")),
                server.person(&format!("bert{i}")),
            )
        })
        .collect();
    thread::scope(|s| {
        for (i, ((a, _), (b, _))) in pairs.iter().enumerate() {
            s.spawn(move || {
                let start = Barrier::new(2);
                let ask = |client: &Client, other: String| {
                    start.wait();
                    client.send_friend_request(&other).unwrap()
                };
                let mut outcomes: Vec<RequestOutcome> = thread::scope(|s| {
                    let one = s.spawn(|| ask(a, format!("bert{i}")));
                    let two = s.spawn(|| ask(b, format!("alice{i}")));
                    vec![one.join().unwrap(), two.join().unwrap()]
                });
                outcomes.sort_by_key(|o| *o == RequestOutcome::Friends);
                assert_eq!(outcomes, [RequestOutcome::Sent, RequestOutcome::Friends]);
            });
        }
    });
    assert_eq!(
        server.number("SELECT count(*) FROM friendships"),
        2 * PAIRS as i64
    );
    assert_eq!(server.number("SELECT count(*) FROM friend_requests"), 0);
}

/// Parallel accepts and requests stop at the limits, and a block racing an
/// accept never leaves both.
#[test]
#[ignore = "needs Postgres: tools/test-server.sh"]
fn parallel_changes_keep_the_rules() {
    const PARALLEL: usize = 6;
    let server = Server::start();
    let (ann, ann_account) = server.person("ann");
    let others: Vec<_> = (0..PARALLEL)
        .map(|i| server.person(&format!("pal{i}")))
        .collect();

    // One friend short of the limit, and six requests to accept at once.
    seed_accounts(&server, "friend", MAX_FRIENDS - 1);
    sql_for(
        &server,
        "INSERT INTO friendships (user_id, friend_id)
         SELECT $1, id FROM users WHERE username LIKE 'seed_friend_%'
         UNION ALL SELECT id, $1 FROM users WHERE username LIKE 'seed_friend_%'",
        &ann_account.id,
    );
    for (client, _) in &others {
        client.send_friend_request("ann").unwrap();
    }
    let start = Barrier::new(PARALLEL);
    let accepted = thread::scope(|s| {
        let tries: Vec<_> = (others.iter())
            .map(|(_, account)| {
                let (ann, start) = (&ann, &start);
                s.spawn(move || {
                    start.wait();
                    ann.accept_friend_request(&account.id)
                })
            })
            .collect();
        tries
            .into_iter()
            .filter_map(|t| match t.join().unwrap() {
                Ok(()) => Some(()),
                Err(e) => {
                    assert_eq!(e.code(), Some(ErrorCode::FriendLimit));
                    None
                }
            })
            .count()
    });
    assert_eq!(accepted, 1);
    assert_eq!(ann.social().unwrap().friends.len() as i64, MAX_FRIENDS);

    // Two requests short of the limit, and six sent at once.
    let (carl, carl_account) = server.person("carl");
    seed_accounts(&server, "out", MAX_OUTGOING_REQUESTS - 2);
    sql_for(
        &server,
        "INSERT INTO friend_requests (sender_id, recipient_id)
         SELECT $1, id FROM users WHERE username LIKE 'seed_out_%'",
        &carl_account.id,
    );
    let start = Barrier::new(PARALLEL);
    let sent = thread::scope(|s| {
        let tries: Vec<_> = (0..PARALLEL)
            .map(|i| {
                let (carl, start) = (&carl, &start);
                s.spawn(move || {
                    start.wait();
                    carl.send_friend_request(&format!("pal{i}"))
                })
            })
            .collect();
        tries
            .into_iter()
            .filter_map(|t| match t.join().unwrap() {
                Ok(outcome) => Some(outcome),
                Err(e) => {
                    assert_eq!(e.code(), Some(ErrorCode::FriendLimit));
                    None
                }
            })
            .collect::<Vec<_>>()
    });
    assert_eq!(sent, [RequestOutcome::Sent; 2]);
    assert_eq!(
        carl.social().unwrap().outgoing.len() as i64,
        MAX_OUTGOING_REQUESTS
    );

    // A block and an accept at once, many times over.
    for i in 0..15 {
        let (asker, asker_account) = server.person(&format!("asker{i}"));
        let (answerer, answerer_account) = server.person(&format!("answerer{i}"));
        asker.send_friend_request(&format!("answerer{i}")).unwrap();
        let start = Barrier::new(2);
        thread::scope(|s| {
            s.spawn(|| {
                start.wait();
                // Refused if the block came first.
                let _ = answerer.accept_friend_request(&asker_account.id);
            });
            s.spawn(|| {
                start.wait();
                asker.block(&answerer_account.id).unwrap();
            });
        });
        assert!(asker.social().unwrap().friends.is_empty());
        assert!(answerer.social().unwrap().friends.is_empty());
    }
    assert_eq!(
        server.number(
            "SELECT count(*) FROM blocks b JOIN friendships f
             ON f.user_id IN (b.blocker_id, b.blocked_id)
                AND f.friend_id IN (b.blocker_id, b.blocked_id)"
        ),
        0
    );
}

#[test]
#[ignore = "needs Postgres: tools/test-server.sh"]
fn a_deleted_account_leaves_no_social_rows() {
    let server = Server::start();
    let (ann, ann_account) = server.person("ann");
    let (bob, bob_account) = server.person("bob");
    let (carl, _) = server.person("carl");
    let (dave, _) = server.person("dave");
    let (erin, erin_account) = server.person("erin");
    let (frank, _) = server.person("frank");
    ann.send_friend_request("bob").unwrap();
    bob.accept_friend_request(&ann_account.id).unwrap();
    ann.send_friend_request("carl").unwrap();
    dave.send_friend_request("ann").unwrap();
    ann.block(&erin_account.id).unwrap();
    frank.block(&ann_account.id).unwrap();
    // A hidden request, from someone she blocks.
    erin.send_friend_request("ann").unwrap();
    share(&ann, Visibility::Friends);
    add_cards(&ann, &[(&new_id(), 1)]);
    read(&bob, &ann_account, 0, None).unwrap();
    assert!(social_rows(&server, &ann_account.id) > 0);
    let bob_rows = social_rows(&server, &bob_account.id);

    ann.delete_account().unwrap();
    assert_eq!(social_rows(&server, &ann_account.id), 0);
    // Only the friendship with ann went.
    assert_eq!(social_rows(&server, &bob_account.id), bob_rows - 2);
    assert!(bob.social().unwrap().friends.is_empty());
    assert_eq!(code(read(&bob, &ann_account, 0, None)), ErrorCode::NotFound);
    assert!(carl.social().unwrap().incoming.is_empty());
    assert!(dave.social().unwrap().outgoing.is_empty());
    assert!(erin.social().unwrap().outgoing.is_empty());
    assert!(frank.social().unwrap().blocked.is_empty());
    assert_eq!(code(bob.block(&ann_account.id)), ErrorCode::NotFound);
    assert_eq!(code(bob.send_friend_request("ann")), ErrorCode::NotFound);
    // The name is free again.
    let (again, _) = server.sign_in("new@x.test");
    again.update_profile(&name("ann")).unwrap();
}

/// Friends deleting their accounts at the same moment: no deadlock, though
/// each removes both rows of their friendship.
#[test]
#[ignore = "needs Postgres: tools/test-server.sh"]
fn friends_deleting_their_accounts_at_once_is_no_deadlock() {
    let server = Server::start();
    for i in 0..10 {
        let (a, a_account) = server.person(&format!("alice{i}"));
        let (b, _) = server.person(&format!("bert{i}"));
        let (c, _) = server.person(&format!("cleo{i}"));
        a.send_friend_request(&format!("bert{i}")).unwrap();
        b.accept_friend_request(&a_account.id).unwrap();
        // Rows both ways in every table.
        a.send_friend_request(&format!("cleo{i}")).unwrap();
        c.send_friend_request(&format!("bert{i}")).unwrap();
        b.send_friend_request(&format!("cleo{i}")).unwrap();
        let start = Barrier::new(2);
        thread::scope(|s| {
            for client in [&a, &b] {
                let start = &start;
                s.spawn(move || {
                    start.wait();
                    client.delete_account().unwrap();
                });
            }
        });
    }
    assert_eq!(server.number("SELECT count(*) FROM friendships"), 0);
    assert_eq!(server.number("SELECT count(*) FROM friend_requests"), 0);
}

#[test]
#[ignore = "needs Postgres: tools/test-server.sh"]
fn profile_pictures_are_set_changed_and_removed() {
    const BOLT: &str = "11111111-1111-4111-8111-111111111111";
    const SERRA: &str = "22222222-2222-4222-8222-222222222222";
    let server = Server::start();
    let (ann, _) = server.person("ann");
    let (bob, _) = server.person("bob");
    let avatar = |card_id: Option<&str>| ProfileUpdate {
        avatar_card_id: Some(card_id.map(Into::into)),
        ..ProfileUpdate::default()
    };

    let profile = ann.update_profile(&avatar(Some(BOLT))).unwrap();
    assert_eq!(profile.avatar_card_id.as_deref(), Some(BOLT));
    assert_eq!(profile.banner_card_id, None);
    assert_eq!(profile.username.as_deref(), Some("ann"));
    let banner = ProfileUpdate {
        banner_card_id: Some(Some(SERRA.into())),
        ..ProfileUpdate::default()
    };
    let profile = ann.update_profile(&banner).unwrap();
    assert_eq!(profile.avatar_card_id.as_deref(), Some(BOLT));
    assert_eq!(profile.banner_card_id.as_deref(), Some(SERRA));
    assert_eq!(ann.social().unwrap().profile, profile);
    assert_eq!(ann.export().unwrap().social.profile, profile);
    assert_eq!(bob.social().unwrap().profile.avatar_card_id, None);

    // Other changes leave them, and only card ids are taken.
    assert_eq!(ann.update_profile(&name("ann")).unwrap(), profile);
    for bad in ["", "bolt", &BOLT.replace('-', ""), &format!("{{{BOLT}}}")] {
        assert_eq!(
            code(ann.update_profile(&avatar(Some(bad)))),
            ErrorCode::Invalid,
            "{bad:?}"
        );
    }
    assert_eq!(ann.social().unwrap().profile, profile);

    let profile = ann.update_profile(&avatar(None)).unwrap();
    assert_eq!(profile.avatar_card_id, None);
    assert_eq!(profile.banner_card_id.as_deref(), Some(SERRA));
}

#[test]
#[ignore = "needs Postgres: tools/test-server.sh"]
fn an_export_has_the_social_side() {
    let server = Server::start();
    let (ann, ann_account) = server.person("ann");
    let (bob, bob_account) = server.person("bob");
    let (carl, _) = server.person("carl");
    let (_dave, _) = server.person("dave");
    let (_erin, erin_account) = server.person("erin");
    share(&ann, Visibility::Friends);
    share(&bob, Visibility::Friends);
    bob.send_friend_request("ann").unwrap();
    ann.accept_friend_request(&bob_account.id).unwrap();
    carl.send_friend_request("ann").unwrap();
    ann.send_friend_request("dave").unwrap();
    ann.block(&erin_account.id).unwrap();

    let social = ann.social().unwrap();
    assert!(social.friends[0].collection.is_some());
    let export = ann.export().unwrap();
    assert_eq!(export.account.id, ann_account.id);
    let mut expected = social;
    expected.friends[0].collection = None;
    assert_eq!(export.social, expected);
    assert_eq!(export.social.profile.username.as_deref(), Some("ann"));
    assert_eq!(export.social.friends.len(), 1);
    assert_eq!(export.social.incoming.len(), 1);
    assert_eq!(export.social.outgoing.len(), 1);
    assert_eq!(export.social.blocked.len(), 1);
}
