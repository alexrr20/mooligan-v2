//! Public decks over HTTP on a real database: who sees them, views, likes and
//! comments.

mod common;

use std::sync::Barrier;
use std::thread;

use common::{Call, Server, batch, categories, deck, new_id};
use scrollrack_core::sync::protocol::{
    Account, COMMENTS_PER_PAGE, Changes, Comment, DeckCardChange, DeckChange, DeckStats, ErrorCode,
    MAX_COMMENT, NewComment, PUBLIC_DECKS_PER_PAGE, PublicDeckSort, PublicDeckSummary,
    PublicDecksRequest, SyncRequest, SyncResponse,
};
use scrollrack_core::sync::{ApiError, Client, Transport};
use uuid::Uuid;

fn push(client: &Client, changes: Changes) -> SyncResponse {
    client
        .sync(&SyncRequest {
            cursor: 0,
            batch: Some(batch(changes)),
            epoch: None,
        })
        .unwrap()
}

fn push_deck(client: &Client, change: DeckChange) -> SyncResponse {
    let changes = Changes {
        decks: vec![change],
        ..Default::default()
    };
    push(client, changes)
}

/// The change that makes a deck public, or private.
fn public(id: &str, public: bool) -> DeckChange {
    DeckChange {
        name: None,
        public: Some(public),
        ..deck(id, "")
    }
}

fn deleted(id: &str) -> DeckChange {
    DeckChange {
        deleted: true,
        ..deck(id, "")
    }
}

/// A new public deck.
fn publish(client: &Client, name: &str) -> String {
    let id = new_id();
    let change = DeckChange {
        public: Some(true),
        ..deck(&id, name)
    };
    push_deck(client, change);
    id
}

fn slot(deck_id: &str, board: &str, card_id: &str, quantity: i64) -> DeckCardChange {
    DeckCardChange {
        deck_id: deck_id.into(),
        board: board.into(),
        card_id: card_id.into(),
        finish: "nonfoil".into(),
        oracle_id: card_id.into(),
        quantity,
    }
}

fn say(text: &str) -> NewComment {
    NewComment {
        id: new_id(),
        text: text.into(),
    }
}

/// The names of the public decks someone finds, in order.
fn names(client: &Client, request: PublicDecksRequest) -> Vec<String> {
    let page = client.public_decks(&request).unwrap();
    page.decks.into_iter().map(|d| d.name).collect()
}

fn all() -> PublicDecksRequest {
    PublicDecksRequest::default()
}

fn stats(views: u64, likes: u64, comments: u64) -> DeckStats {
    DeckStats {
        views,
        likes,
        comments,
    }
}

/// How the owner is told a deck is doing.
fn told(owner: &Client, id: &str) -> Option<DeckStats> {
    let decks = owner.social().unwrap().decks;
    decks.into_iter().find(|d| d.deck_id == id).map(|d| d.stats)
}

fn texts(client: &Client, owner: &Account, id: &str) -> Vec<String> {
    let page = client.deck_comments(&owner.id, id, None).unwrap();
    page.comments.into_iter().map(|c| c.text).collect()
}

/// The code and the message, which don't vary with the reason a deck can't
/// be seen.
fn refusal<T: std::fmt::Debug>(result: Result<T, ApiError>) -> (ErrorCode, String) {
    match result.unwrap_err() {
        ApiError::Server(body) => (body.code, body.message),
        e => panic!("{e}"),
    }
}

fn hidden() -> (ErrorCode, String) {
    (ErrorCode::NotFound, "no such deck".into())
}

/// Every way to get at a deck is refused, in the same words.
#[track_caller]
fn assert_hidden(client: &Client, owner: &Account, id: &str) {
    let owner = &owner.id;
    assert_eq!(refusal(client.public_deck(owner, id)), hidden());
    assert_eq!(refusal(client.like_deck(owner, id, true)), hidden());
    assert_eq!(refusal(client.like_deck(owner, id, false)), hidden());
    assert_eq!(refusal(client.deck_comments(owner, id, None)), hidden());
    let comment = client.add_deck_comment(owner, id, &say("Hi"));
    assert_eq!(refusal(comment), hidden());
    let found = client.public_decks(&all()).unwrap().decks;
    let listed = |d: &PublicDeckSummary| d.id == id && d.owner.id == *owner;
    assert!(!found.iter().any(listed), "{found:?}");
}

#[test]
#[ignore = "needs Postgres: tools/test-server.sh"]
fn a_deck_is_private_until_made_public() {
    let server = Server::start();
    let (ann, ann_account) = server.person("ann");
    let (bob, _) = server.person("bob");
    let (id, bolt, gone, forest) = (new_id(), new_id(), new_id(), new_id());
    let new = Changes {
        decks: vec![DeckChange {
            description: Some("Win.".into()),
            format: Some(Some("modern".into())),
            bracket: Some(Some(1)),
            ..deck(&id, "Burn")
        }],
        deck_cards: vec![
            slot(&id, "main", &bolt, 4),
            slot(&id, "main", &gone, 1),
            slot(&id, "main", &forest, 20),
            slot(&id, "side", &bolt, 2),
        ],
        deck_categories: vec![
            categories(&id, &bolt, &["Burn", "Removal"]),
            categories(&id, &gone, &["Secret"]),
        ],
        ..Default::default()
    };
    let page = push(&ann, new);
    assert!(!page.decks[0].public);
    let without = Changes {
        deck_cards: vec![slot(&id, "main", &gone, 0)],
        ..Default::default()
    };
    push(&ann, without);
    assert_hidden(&bob, &ann_account, &id);

    let page = push_deck(&ann, public(&id, true));
    assert!(page.decks[0].public);
    assert_eq!(page.decks[0].name, "Burn", "the rest stays");
    let seen = bob.public_deck(&ann_account.id, &id).unwrap();
    assert_eq!(seen.owner.username, "ann");
    assert_eq!(seen.owner.id, ann_account.id);
    assert_eq!(
        (seen.deck.name.as_str(), seen.deck.description.as_str()),
        ("Burn", "Win.")
    );
    assert_eq!(seen.deck.bracket, Some(1));
    assert_eq!(seen.cards.len(), 3, "without the removed one");
    let named: Vec<_> = (seen.categories.iter())
        .map(|c| (&c.oracle_id, c.categories.join(", ")))
        .collect();
    assert_eq!(named, [(&bolt, "Burn, Removal".to_string())], "nor its");
    assert!(!seen.liked);
    let found = bob.public_decks(&all()).unwrap();
    assert!(!found.more);
    let [found] = found.decks.as_slice() else {
        panic!("{found:?}")
    };
    assert_eq!((found.cards, &found.id), (24, &id));
    assert_eq!(found.cover_card_id.as_ref(), Some(&bolt), "not a basic");
    assert_eq!(found.format.as_deref(), Some("modern"));
    assert!(found.published_at > 0);

    // Private again: gone for others, not for its owner.
    push_deck(&ann, public(&id, false));
    assert_hidden(&bob, &ann_account, &id);
    let own = ann.public_deck(&ann_account.id, &id).unwrap();
    assert_eq!(own.deck.name, "Burn");
    // And deleted, for everyone.
    push_deck(&ann, public(&id, true));
    push_deck(&ann, deleted(&id));
    assert_hidden(&bob, &ann_account, &id);
    assert_eq!(refusal(ann.public_deck(&ann_account.id, &id)), hidden());
}

#[test]
#[ignore = "needs Postgres: tools/test-server.sh"]
fn a_deck_needs_an_owner_with_a_name() {
    let server = Server::start();
    let (ann, ann_account) = server.sign_in("ann@x.test");
    let (bob, _) = server.person("bob");
    let id = publish(&ann, "Burn");
    assert_hidden(&bob, &ann_account, &id);
    let name = scrollrack_core::sync::protocol::ProfileUpdate {
        username: Some("ann".into()),
        ..Default::default()
    };
    ann.update_profile(&name).unwrap();
    assert_eq!(names(&bob, all()), ["Burn"]);
}

#[test]
#[ignore = "needs Postgres: tools/test-server.sh"]
fn the_same_deck_id_in_two_accounts_is_two_decks() {
    let server = Server::start();
    let (ann, ann_account) = server.person("ann");
    let (bob, bob_account) = server.person("bob");
    let (eve, _) = server.person("eve");
    let id = publish(&ann, "Ann's");
    push_deck(&bob, deck(&id, "Bob's"));
    assert_hidden(&eve, &bob_account, &id);
    eve.like_deck(&ann_account.id, &id, true).unwrap();
    push_deck(&bob, public(&id, true));
    let theirs = eve.public_deck(&bob_account.id, &id).unwrap();
    assert_eq!((theirs.deck.name.as_str(), theirs.liked), ("Bob's", false));
    push_deck(&bob, deleted(&id));
    let hers = eve.public_deck(&ann_account.id, &id).unwrap();
    assert_eq!((hers.deck.name.as_str(), hers.liked), ("Ann's", true));
}

#[test]
#[ignore = "needs Postgres: tools/test-server.sh"]
fn a_view_counts_once_a_day_and_never_for_the_owner() {
    let server = Server::start();
    let (ann, ann_account) = server.person("ann");
    let (bob, _) = server.person("bob");
    // Looking needs an account, but no username.
    let (eve, _) = server.sign_in("eve@x.test");
    let id = publish(&ann, "Burn");
    let views = |client: &Client| {
        let deck = client.public_deck(&ann_account.id, &id).unwrap();
        deck.stats.views
    };
    assert_eq!(views(&ann), 0);
    assert_eq!(views(&bob), 1);
    assert_eq!(views(&bob), 1, "the same person, on any device");
    assert_eq!(views(&eve), 2);
    assert_eq!(told(&ann, &id), Some(stats(2, 0, 0)));
    // Listing isn't looking.
    assert_eq!(bob.public_decks(&all()).unwrap().decks[0].stats.views, 2);

    server.execute("UPDATE rate_limits SET expires_at = now() - interval '1 second'");
    assert_eq!(views(&bob), 3, "a day later");
    // What told that someone looked goes once it isn't needed.
    let left = server.number("SELECT count(*) FROM rate_limits WHERE expires_at <= now()");
    assert_eq!(left, 0);
    assert_eq!(
        server.number("SELECT count(*) FROM users WHERE version > 0"),
        1,
        "nobody's devices have to hear of a view"
    );
}

#[test]
#[ignore = "needs Postgres: tools/test-server.sh"]
fn likes_are_one_each() {
    let server = Server::start();
    let (ann, ann_account) = server.person("ann");
    let (bob, _) = server.person("bob");
    let (eve, _) = server.sign_in("eve@x.test");
    let id = publish(&ann, "Burn");
    let like = |client: &Client, on| client.like_deck(&ann_account.id, &id, on);
    assert_eq!(like(&bob, true).unwrap().likes, 1);
    assert_eq!(like(&bob, true).unwrap().likes, 1);
    assert_eq!(like(&eve, true).unwrap().likes, 2);
    assert!(bob.public_deck(&ann_account.id, &id).unwrap().liked);
    assert_eq!(like(&bob, false).unwrap().likes, 1);
    assert_eq!(like(&bob, false).unwrap().likes, 1);
    assert!(!bob.public_deck(&ann_account.id, &id).unwrap().liked);
    assert_eq!(refusal(like(&ann, true)).0, ErrorCode::Invalid);
    assert_eq!(told(&ann, &id), Some(stats(1, 1, 0)));

    // Private for a while: nothing is lost, and nothing is told.
    push_deck(&ann, public(&id, false));
    assert_eq!(told(&ann, &id), None);
    assert_eq!(refusal(like(&eve, true)), hidden());
    push_deck(&ann, public(&id, true));
    assert_eq!(told(&ann, &id), Some(stats(1, 1, 0)));

    // Taken back from a deck that can't be seen, all the same.
    push_deck(&ann, public(&id, false));
    assert_eq!(refusal(like(&eve, false)), hidden());
    assert_eq!(server.number("SELECT count(*) FROM deck_likes"), 0);
}

#[test]
#[ignore = "needs Postgres: tools/test-server.sh"]
fn comments_are_posted_once_and_deleted_by_author_or_owner() {
    let server = Server::start();
    let (ann, ann_account) = server.person("ann");
    let (bob, bob_account) = server.person("bob");
    let (eve, _) = server.person("eve");
    let id = publish(&ann, "Burn");
    let owner = &ann_account.id;

    let first = say("  Nice deck! \n\n\n\nReally.\0 ");
    let posted = bob.add_deck_comment(owner, &id, &first).unwrap();
    assert_eq!(posted.text, "Nice deck!\n\nReally.");
    assert_eq!(posted.author.username, "bob");
    assert_eq!(posted.author.id, bob_account.id);
    assert!(posted.created_at > 0);
    // The answer was lost, and it's sent again.
    assert_eq!(bob.add_deck_comment(owner, &id, &first).unwrap(), posted);
    // Someone else can't take its id.
    let taken = eve.add_deck_comment(owner, &id, &first);
    assert_eq!(refusal(taken).0, ErrorCode::Invalid);
    let answer = ann.add_deck_comment(owner, &id, &say("Thanks")).unwrap();
    let third = eve.add_deck_comment(owner, &id, &say("Meh")).unwrap();
    assert_eq!(
        texts(&eve, &ann_account, &id),
        ["Meh", "Thanks", "Nice deck!\n\nReally."],
        "newest first"
    );
    assert_eq!(told(&ann, &id).unwrap().comments, 3);

    let delete = |client: &Client, c: &Comment| client.delete_deck_comment(owner, &id, &c.id);
    assert_eq!(refusal(delete(&eve, &posted)).0, ErrorCode::NotFound);
    delete(&bob, &posted).unwrap();
    delete(&bob, &posted).unwrap();
    delete(&ann, &third).unwrap();
    assert_eq!(refusal(delete(&bob, &answer)).0, ErrorCode::NotFound);
    assert_eq!(texts(&bob, &ann_account, &id), ["Thanks"]);

    for bad in ["", " \n ", &"x".repeat(MAX_COMMENT + 1)] {
        let refused = bob.add_deck_comment(owner, &id, &say(bad));
        assert_eq!(refusal(refused).0, ErrorCode::Invalid, "{bad:?}");
    }
    let odd_id = NewComment {
        id: "1".into(),
        text: "Hi".into(),
    };
    let refused = bob.add_deck_comment(owner, &id, &odd_id);
    assert_eq!(refusal(refused).0, ErrorCode::Invalid);
}

#[test]
#[ignore = "needs Postgres: tools/test-server.sh"]
fn commenting_needs_a_username_and_has_a_daily_limit() {
    let server = Server::start();
    let (ann, ann_account) = server.person("ann");
    let (eve, _) = server.sign_in("eve@x.test");
    let id = publish(&ann, "Burn");
    let owner = &ann_account.id;
    let refused = eve.add_deck_comment(owner, &id, &say("Hi"));
    assert_eq!(refusal(refused).0, ErrorCode::UsernameRequired);
    assert!(texts(&eve, &ann_account, &id).is_empty(), "reading doesn't");

    ann.add_deck_comment(owner, &id, &say("Hi")).unwrap();
    server.execute("UPDATE rate_limits SET count = 1000000");
    let refused = ann.add_deck_comment(owner, &id, &say("Hi"));
    assert_eq!(refusal(refused).0, ErrorCode::RateLimited);
}

#[test]
#[ignore = "needs Postgres: tools/test-server.sh"]
fn comments_come_in_pages() {
    let server = Server::start();
    let (ann, ann_account) = server.person("ann");
    let id = publish(&ann, "Burn");
    let (user, deck_id): (Uuid, Uuid) = (ann_account.id.parse().unwrap(), id.parse().unwrap());
    let total = COMMENTS_PER_PAGE * 2 + 1;
    server.block_on(async {
        let mut conn = server.connect().await;
        sqlx::query(
            "INSERT INTO deck_comments (id, owner_id, deck_id, author_id, text)
             SELECT gen_random_uuid(), $1, $2, $1, n::text FROM generate_series(1, $3) n",
        )
        .bind(user)
        .bind(deck_id)
        .bind(total as i32)
        .execute(&mut conn)
        .await
        .unwrap();
    });
    let mut seen = Vec::new();
    let mut before = None;
    loop {
        let page = ann.deck_comments(&ann_account.id, &id, before).unwrap();
        assert!(page.comments.len() <= COMMENTS_PER_PAGE);
        // Deleting what a page ended with doesn't lose the place.
        let last = page.comments.last().unwrap().id.clone();
        ann.delete_deck_comment(&ann_account.id, &id, &last)
            .unwrap();
        seen.extend(page.comments.into_iter().map(|c| c.text));
        before = page.before;
        if before.is_none() {
            break;
        }
    }
    let want: Vec<String> = (1..=total).rev().map(|n| n.to_string()).collect();
    assert_eq!(seen, want);
}

#[test]
#[ignore = "needs Postgres: tools/test-server.sh"]
fn blocks_go_both_ways() {
    let server = Server::start();
    let (ann, ann_account) = server.person("ann");
    let (bob, bob_account) = server.person("bob");
    let (eve, eve_account) = server.person("eve");
    let id = publish(&ann, "Burn");
    let owner = &ann_account.id;
    for (client, text) in [(&bob, "From bob"), (&eve, "From eve")] {
        client.add_deck_comment(owner, &id, &say(text)).unwrap();
    }

    // Between readers: only the one who blocks stops seeing the other.
    bob.block(&eve_account.id).unwrap();
    assert_eq!(texts(&bob, &ann_account, &id), ["From bob"]);
    assert_eq!(texts(&eve, &ann_account, &id).len(), 2);
    assert_eq!(texts(&ann, &ann_account, &id).len(), 2);

    // By the owner: the deck is gone for them, and their comment for all.
    ann.block(&bob_account.id).unwrap();
    assert_hidden(&bob, &ann_account, &id);
    assert_eq!(texts(&eve, &ann_account, &id), ["From eve"]);
    assert_eq!(texts(&ann, &ann_account, &id), ["From eve"]);
    let seen = eve.public_deck(owner, &id).unwrap();
    assert_eq!(seen.stats.comments, 1);
    assert_eq!(told(&ann, &id).unwrap().comments, 1);
    ann.unblock(&bob_account.id).unwrap();
    assert_eq!(texts(&eve, &ann_account, &id).len(), 2);

    // By the reader: likewise gone, or they'd be told of someone they block.
    eve.block(&ann_account.id).unwrap();
    assert_hidden(&eve, &ann_account, &id);
    assert_eq!(names(&bob, all()), ["Burn"]);
}

#[test]
#[ignore = "needs Postgres: tools/test-server.sh"]
fn public_decks_are_sorted_searched_and_paged() {
    let server = Server::start();
    let (ann, ann_account) = server.person("ann");
    let (bob, bob_account) = server.person("bob");
    let (eve, _) = server.person("eve");
    let burn = publish(&ann, "Burn 100%");
    let elves = publish(&ann, "Élves");
    let mill = publish(&bob, "Mill");
    let times = |n: i64| [(&burn, n), (&elves, n + 1), (&mill, n + 2)];
    server.block_on(async {
        let mut conn = server.connect().await;
        for (id, at) in times(1000) {
            sqlx::query("UPDATE decks SET published_at = $2 WHERE id = $1")
                .bind(id.parse::<Uuid>().unwrap())
                .bind(at)
                .execute(&mut conn)
                .await
                .unwrap();
        }
    });
    let by = |sort| PublicDecksRequest { sort, ..all() };
    assert_eq!(names(&eve, all()), ["Mill", "Élves", "Burn 100%"]);
    // Making one private and public again doesn't bring it to the front.
    push_deck(&ann, public(&burn, false));
    push_deck(&ann, public(&burn, true));
    assert_eq!(names(&eve, all()), ["Mill", "Élves", "Burn 100%"]);

    for client in [&bob, &eve] {
        client.like_deck(&ann_account.id, &burn, true).unwrap();
    }
    eve.like_deck(&ann_account.id, &elves, true).unwrap();
    assert_eq!(
        names(&eve, by(PublicDeckSort::Likes)),
        ["Burn 100%", "Élves", "Mill"]
    );
    eve.public_deck(&ann_account.id, &elves).unwrap();
    assert_eq!(
        names(&eve, by(PublicDeckSort::Views)),
        ["Élves", "Mill", "Burn 100%"]
    );

    let search = |text: &str| {
        let request = PublicDecksRequest {
            search: text.into(),
            ..all()
        };
        names(&eve, request)
    };
    assert_eq!(search(" MIL "), ["Mill"]);
    assert_eq!(search("éLV"), ["Élves"]);
    assert_eq!(search("Ann"), ["Élves", "Burn 100%"], "by their owner");
    assert_eq!(search("%"), ["Burn 100%"]);
    assert!(search("nothing like it").is_empty());
    let long = PublicDecksRequest {
        search: "x".repeat(1000),
        ..all()
    };
    assert_eq!(refusal(eve.public_decks(&long)).0, ErrorCode::Invalid);

    // Only friends'.
    let friends = || PublicDecksRequest {
        friends: true,
        ..all()
    };
    assert!(names(&eve, friends()).is_empty());
    eve.send_friend_request("bob").unwrap();
    bob.send_friend_request("eve").unwrap();
    assert_eq!(names(&eve, friends()), ["Mill"]);
    assert!(names(&bob, friends()).is_empty(), "not one's own");

    let many = (0..PUBLIC_DECKS_PER_PAGE).map(|i| DeckChange {
        public: Some(true),
        ..deck(&new_id(), &format!("Deck {i}"))
    });
    let changes = Changes {
        decks: many.collect(),
        ..Default::default()
    };
    push(&bob, changes);
    let mut found = Vec::new();
    loop {
        let request = PublicDecksRequest {
            offset: found.len() as u32,
            ..all()
        };
        let page = eve.public_decks(&request).unwrap();
        assert!(page.decks.len() <= PUBLIC_DECKS_PER_PAGE);
        found.extend(page.decks.into_iter().map(|d| (d.owner.id, d.id)));
        if !page.more {
            break;
        }
    }
    assert_eq!(found.len(), PUBLIC_DECKS_PER_PAGE + 3);
    assert_eq!(found.last(), Some(&(ann_account.id.clone(), burn)));
    found.sort();
    found.dedup();
    assert_eq!(found.len(), PUBLIC_DECKS_PER_PAGE + 3, "none twice");
    let _ = bob_account;
}

#[test]
#[ignore = "needs Postgres: tools/test-server.sh"]
fn a_deck_is_shown_with_its_banner_or_commander() {
    let server = Server::start();
    let (ann, _) = server.person("ann");
    let id = publish(&ann, "Commander");
    let (leader, card, picked) = (new_id(), new_id(), new_id());
    let cover = || {
        let found = ann.public_decks(&all()).unwrap();
        found.decks[0].cover_card_id.clone()
    };
    assert_eq!(cover(), None, "it's empty");
    let cards = Changes {
        deck_cards: vec![
            slot(&id, "main", &card, 4),
            slot(&id, "commander", &leader, 1),
        ],
        ..Default::default()
    };
    push(&ann, cards);
    assert_eq!(cover(), Some(leader));
    let banner = DeckChange {
        name: None,
        banner_card_id: Some(Some(picked.clone())),
        banner_position: Some(None),
        ..deck(&id, "")
    };
    push_deck(&ann, banner);
    assert_eq!(cover(), Some(picked));
}

/// Rows about what people did with decks.
fn rows(server: &Server) -> (i64, i64, i64) {
    (
        server.number("SELECT count(*) FROM deck_views"),
        server.number("SELECT count(*) FROM deck_likes"),
        server.number("SELECT count(*) FROM deck_comments"),
    )
}

#[test]
#[ignore = "needs Postgres: tools/test-server.sh"]
fn deleting_a_deck_or_an_account_leaves_nothing() {
    let server = Server::start();
    let (ann, ann_account) = server.person("ann");
    let (bob, bob_account) = server.person("bob");
    let (first, second) = (publish(&ann, "First"), publish(&ann, "Second"));
    let bobs = publish(&bob, "Bob's");
    let visit = |client: &Client, owner: &Account, id: &str| {
        client.public_deck(&owner.id, id).unwrap();
        client.like_deck(&owner.id, id, true).unwrap();
        client.add_deck_comment(&owner.id, id, &say("Hi")).unwrap();
    };
    visit(&bob, &ann_account, &first);
    visit(&bob, &ann_account, &second);
    visit(&ann, &bob_account, &bobs);
    assert_eq!(rows(&server), (3, 3, 3));

    let export = bob.export().unwrap();
    assert_eq!(export.likes.len(), 2);
    assert_eq!(export.likes[0].deck_id, second, "newest first");
    assert_eq!(export.comments.len(), 2);
    assert_eq!(export.comments[1].owner_id, ann_account.id);
    assert_eq!(export.social.decks[0].stats, stats(1, 1, 1));
    assert!(export.decks[0].public);

    push_deck(&ann, deleted(&first));
    assert_eq!(rows(&server), (2, 2, 2));
    // With what was left on others' decks, and what others left there.
    bob.delete_account().unwrap();
    assert_eq!(rows(&server), (1, 0, 0));
    assert_eq!(told(&ann, &second), Some(stats(1, 0, 0)));
}

#[test]
#[ignore = "needs Postgres: tools/test-server.sh"]
fn a_like_and_a_deletion_at_once_leave_no_like() {
    let server = Server::start();
    let (ann, ann_account) = server.person("ann");
    let fans: Vec<Client> = (0..4)
        .map(|i| server.person(&format!("fan{i}")).0)
        .collect();
    for _ in 0..15 {
        let id = publish(&ann, "Burn");
        let start = Barrier::new(fans.len() + 1);
        thread::scope(|scope| {
            for fan in &fans {
                scope.spawn(|| {
                    start.wait();
                    let owner = &ann_account.id;
                    for result in [
                        fan.like_deck(owner, &id, true).map(drop),
                        fan.add_deck_comment(owner, &id, &say("Hi")).map(drop),
                        fan.public_deck(owner, &id).map(drop),
                    ] {
                        if result.is_err() {
                            assert_eq!(refusal(result), hidden());
                        }
                    }
                });
            }
            start.wait();
            push_deck(&ann, deleted(&id));
        });
        assert_eq!(rows(&server), (0, 0, 0));
    }
}

#[test]
#[ignore = "needs Postgres: tools/test-server.sh"]
fn accounts_that_like_each_other_can_go_at_once() {
    let server = Server::start();
    for round in 0..8 {
        let people: Vec<_> = (0..3)
            .map(|i| server.person(&format!("p{round}_{i}")))
            .collect();
        let decks: Vec<String> = people.iter().map(|(c, _)| publish(c, "Deck")).collect();
        for (i, (client, _)) in people.iter().enumerate() {
            for (j, (_, owner)) in people.iter().enumerate() {
                if i != j {
                    client.like_deck(&owner.id, &decks[j], true).unwrap();
                }
                let comment = say("Hi");
                client
                    .add_deck_comment(&owner.id, &decks[j], &comment)
                    .unwrap();
            }
        }
        let start = Barrier::new(people.len());
        thread::scope(|scope| {
            for (client, _) in &people {
                scope.spawn(|| {
                    start.wait();
                    client.delete_account().unwrap();
                });
            }
        });
        assert_eq!(rows(&server), (0, 0, 0));
    }
    assert_eq!(server.number("SELECT count(*) FROM users"), 0);
}

#[test]
#[ignore = "needs Postgres: tools/test-server.sh"]
fn paths_that_make_no_sense_are_refused() {
    let server = Server::start();
    let (token, account) = server.sign_in_for_token("ann@x.test");
    let id = new_id();
    let call = |method, path: String| Call {
        token: Some(token.clone()),
        ..Call::new(method, &path)
    };
    let owner = &account.id;
    for path in [
        format!("/v1/people/x/decks/{id}"),
        format!("/v1/people/{owner}/decks/x"),
        format!("/v1/people/{owner}/decks/{id}/comments"),
    ] {
        assert_eq!(call("GET", path).send(&server).error(), ErrorCode::NotFound);
    }
    let odd = format!("/v1/people/{owner}/decks/{id}/comments?before=x");
    assert_eq!(call("GET", odd).send(&server).error(), ErrorCode::Invalid);
    let signed_out = Call::new("GET", &format!("/v1/people/{owner}/decks/{id}"));
    assert_eq!(signed_out.send(&server).error(), ErrorCode::Unauthorized);
}
