use std::cell::RefCell;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};

use rusqlite::Connection;

use super::*;
use crate::collection::{self, Slot};
use crate::deck_sites::{Error as SiteError, Having, Listing, SiteDeck};
use crate::decks::tests::{Print, catalog, insert_print};
use crate::groups::Kind;
use crate::model::color::{G, R};
use crate::model::format;

const MARKET: Marketplace = Marketplace::TcgPlayer;

/// [`catalog`] with everything legal, and an Elf to lead a deck.
fn user() -> Connection {
    let conn = catalog();
    insert_print(
        &conn,
        &Print {
            id: "lathril",
            oracle_id: Some("o-lathril"),
            name: "Lathril, Blade of the Elves",
            set: "khc",
            number: "1",
            released: "2021-02-05",
            type_line: "Legendary Creature — Elf Noble",
            cmc: 4.,
            colors: G,
            usd: None,
            usd_foil: None,
            eur: None,
        },
    );
    conn.execute(
        "UPDATE cards SET legal_formats = ?1",
        [format::bit(FORMAT).unwrap()],
    )
    .unwrap();
    conn
}

fn own(conn: &Connection, cards: &[(&str, i32)]) {
    for (card, n) in cards {
        collection::add(conn, &Slot::new(*card), *n).unwrap();
    }
}

struct TempStore(PathBuf);

impl TempStore {
    fn new() -> Self {
        static COUNT: AtomicU32 = AtomicU32::new(0);
        let n = COUNT.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("scrollrack-decks-{}-{n}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        TempStore(dir)
    }

    fn open(&self) -> Store {
        Store::open(&self.0.join(Store::FILE)).unwrap()
    }
}

impl Drop for TempStore {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A site with decks, by the cards they're found with and by id.
#[derive(Default)]
struct Fake {
    listed: HashMap<String, Vec<Listing>>,
    decks: HashMap<i64, String>,
    asked: RefCell<Vec<String>>,
    /// Answer so many requests, then no more.
    patience: Option<usize>,
}

impl Fake {
    fn with(mut self, card: &str, id: i64, views: i64, text: impl Into<String>) -> Self {
        self.listed.entry(card.into()).or_default().push(Listing {
            id,
            name: format!("Deck {id}"),
            owner: "someone".into(),
            views,
            comments: 0,
            size: 100,
            colors: R,
            tags: Vec::new(),
        });
        self.decks.insert(id, text.into());
        self
    }

    fn ask(&self, what: String) -> Result<(), SiteError> {
        let mut asked = self.asked.borrow_mut();
        asked.push(what);
        match self.patience {
            Some(n) if asked.len() > n => Err(SiteError::Busy("Archidekt")),
            _ => Ok(()),
        }
    }

    fn asked(&self) -> Vec<String> {
        self.asked.take()
    }
}

impl Site for &Fake {
    fn popular(&self, having: &Having) -> Result<Vec<Listing>, SiteError> {
        let (Having::Card(name) | Having::Commander(name)) = having;
        self.ask(name.clone())?;
        Ok(self.listed.get(name).cloned().unwrap_or_default())
    }

    fn deck(&self, id: i64) -> Result<SiteDeck, SiteError> {
        self.ask(id.to_string())?;
        match self.decks.get(&id) {
            Some(text) if !text.is_empty() => Ok(SiteDeck {
                name: None,
                format: Some(FORMAT),
                text: text.clone(),
                likes: 0,
            }),
            _ => Err(SiteError::NotFound("Archidekt")),
        }
    }
}

const KRENKO: &str = "Krenko, Mob Boss";
const LATHRIL: &str = "Lathril, Blade of the Elves";

fn krenko(cards: &str, lands: u32) -> String {
    format!("Deck\n{cards}\n{lands} Mountain\n\nCommander\n1 {KRENKO}\n")
}

fn run(search: &mut Search<&Fake>, conn: &Connection) -> Result<(), Error> {
    while search.step(conn)? {}
    Ok(())
}

/// For decks with the cards of the collection. How many it found.
fn search(site: &Fake, conn: &Connection, store: &TempStore) -> u32 {
    let pool = Pool::load(conn, None).unwrap();
    let mut search = Search::new(site, store.open(), conn, pool).unwrap();
    run(&mut search, conn).unwrap();
    search.progress().found
}

fn for_krenko<'a>(site: &'a Fake, conn: &Connection, store: &TempStore) -> Search<&'a Fake> {
    let pool = Pool::load(conn, None).unwrap();
    Search::led_by(site, store.open(), conn, pool, KRENKO).unwrap()
}

fn search_krenko(site: &Fake, conn: &Connection, store: &TempStore) -> u32 {
    let mut search = for_krenko(site, conn, store);
    run(&mut search, conn).unwrap();
    search.progress().found
}

fn found(conn: &Connection, temp: &TempStore, pool: &Pool) -> Vec<Match> {
    let found = matches(conn, &temp.open(), pool, MARKET).unwrap();
    assert!(!found.outdated);
    found.decks
}

fn ids(matches: &[Match]) -> Vec<i64> {
    matches.iter().map(|m| m.id).collect()
}

#[test]
fn the_closest_deck_comes_first() {
    let conn = user();
    let temp = TempStore::new();
    // The Oracle card counts, in any printing, and only once.
    own(&conn, &[("krenko", 1), ("bolt-2xm", 4)]);
    let site = Fake::default()
        .with(KRENKO, 1, 900, krenko("1 Goblin Guide", 98))
        .with(
            KRENKO,
            2,
            10,
            krenko("1 Lightning Bolt (M10) 146\n1 Goblin Guide", 97),
        )
        .with(KRENKO, 3, 10, krenko("1 Lightning Bolt", 98));
    assert_eq!(search_krenko(&site, &conn, &temp), 3);
    assert_eq!(site.asked(), [KRENKO, "1", "2", "3"], "most viewed first");

    let pool = Pool::load(&conn, None).unwrap();
    let found = found(&conn, &temp, &pool);
    assert_eq!(ids(&found), [3, 2, 1]);
    assert_eq!(
        (found.iter().map(|m| (m.have, m.needed, m.percent()))).collect::<Vec<_>>(),
        [(2, 2, 100), (2, 3, 66), (1, 2, 50)],
        "basic lands don't count"
    );
    let closest = &found[1];
    assert_eq!(closest.led_by(), KRENKO);
    assert_eq!(closest.color_identity, R);
    assert_eq!(closest.art.as_deref(), Some("krenko/art"));
    assert_eq!(closest.url(), "https://archidekt.com/decks/2");
    assert_eq!(
        (closest.to_buy(), closest.cost, closest.unpriced),
        (1, 3., 0)
    );

    let lacks = missing(&conn, &temp.open(), &pool, 2, MARKET).unwrap();
    let lacks: Vec<_> = (lacks.iter())
        .map(|c| (c.name.as_str(), c.quantity, c.needed, c.basic_land))
        .collect();
    assert_eq!(
        lacks,
        [("Goblin Guide", 1, 1, false), ("Mountain", 97, 97, true)]
    );
    assert!(matches!(
        missing(&conn, &temp.open(), &pool, 9, MARKET),
        Err(Error::NoDeck)
    ));
}

#[test]
fn a_new_card_changes_the_order_without_the_site() {
    let conn = user();
    let temp = TempStore::new();
    own(&conn, &[("krenko", 1), ("bolt-m10", 1)]);
    let site = Fake::default()
        .with(KRENKO, 1, 0, krenko("1 Lightning Bolt", 98))
        .with(KRENKO, 2, 0, krenko("1 Goblin Guide", 98));
    search_krenko(&site, &conn, &temp);
    site.asked();
    let order = || {
        let pool = Pool::load(&conn, None).unwrap();
        ids(&found(&conn, &temp, &pool))
    };
    assert_eq!(order(), [1, 2]);
    own(&conn, &[("bolt-m10", -1), ("guide", 1)]);
    assert_eq!(order(), [2, 1]);
    assert_eq!(site.asked(), [""; 0]);
}

#[test]
fn a_group_is_built_from_but_the_collection_needs_no_buying() {
    let conn = user();
    let temp = TempStore::new();
    own(&conn, &[("krenko", 1), ("bolt-m10", 1)]);
    let bulk = groups::create(&conn, "Bulk", Kind::Owned).unwrap();
    groups::add(&conn, &bulk.id, &Slot::new("bolt-m10"), 1).unwrap();
    let site = Fake::default().with(KRENKO, 1, 0, krenko("1 Lightning Bolt\n1 Goblin Guide", 97));
    search_krenko(&site, &conn, &temp);
    assert_eq!(site.asked(), [KRENKO, "1"]);

    // What was found for the collection wasn't for the group, but doesn't have
    // to be read again.
    let pool = Pool::load(&conn, Some(&bulk.id)).unwrap();
    assert_eq!(found(&conn, &temp, &pool), []);
    let mut search = Search::led_by(&site, temp.open(), &conn, pool.clone(), KRENKO).unwrap();
    run(&mut search, &conn).unwrap();
    assert_eq!(search.progress().found, 1);
    assert_eq!(site.asked(), [KRENKO]);
    let found = found(&conn, &temp, &pool);
    let m = &found[0];
    assert_eq!((m.have, m.needed, m.elsewhere, m.to_buy()), (1, 3, 1, 1));
    assert_eq!(m.cost, 3.);
    let lacks = missing(&conn, &temp.open(), &pool, 1, MARKET).unwrap();
    assert_eq!(lacks[0].name, "Goblin Guide");
    assert_eq!(lacks.len(), 2, "with the lands");

    groups::delete(&conn, &bulk.id).unwrap();
    assert!(matches!(
        Pool::load(&conn, Some(&bulk.id)),
        Err(Error::Group(groups::Error::NotFound(_)))
    ));

    let wishes = groups::create(&conn, "Wishes", Kind::Wanted).unwrap();
    assert!(matches!(
        Pool::load(&conn, Some(&wishes.id)),
        Err(Error::Wanted(_))
    ));
}

/// Two searches can both be about to read a deck.
#[test]
fn a_deck_that_is_read_again_stays_found() {
    let conn = user();
    let temp = TempStore::new();
    let site = Fake::default().with(KRENKO, 1, 5, krenko("1 Goblin Guide", 98));
    assert_eq!(search_krenko(&site, &conn, &temp), 1);
    let mut listing = site.listed[KRENKO][0].clone();
    listing.views = 9;
    let store = temp.open();
    let cards = store.deck(1).unwrap().unwrap().cards;
    store.put(&listing, 2, "", &cards[..1]).unwrap();
    let pool = Pool::load(&conn, None).unwrap();
    let decks = store.decks(&pool).unwrap();
    assert_eq!(decks.len(), 1);
    assert_eq!((decks[0].views, decks[0].likes), (9, 2));
    assert_eq!(decks[0].cards, cards[..1]);
}

#[test]
fn decks_that_cannot_be_built_are_read_once() {
    let conn = user();
    let temp = TempStore::new();
    conn.execute("UPDATE cards SET legal_formats = 0 WHERE id = 'guide'", [])
        .unwrap();
    let mut site = Fake::default()
        .with(KRENKO, 1, 9, krenko("1 Goblin Guide", 98))
        .with(KRENKO, 2, 8, krenko("1 Some New Card", 98))
        .with(KRENKO, 3, 7, krenko("", 98))
        .with(KRENKO, 4, 6, "")
        .with(KRENKO, 5, 5, krenko("", 99));
    // Not worth reading.
    site.listed.get_mut(KRENKO).unwrap()[2].size = 99;
    assert_eq!(search_krenko(&site, &conn, &temp), 1);
    assert_eq!(site.asked(), [KRENKO, "1", "2", "4", "5"]);
    let pool = Pool::load(&conn, None).unwrap();
    assert_eq!(ids(&found(&conn, &temp, &pool)), [5]);
    assert_eq!(search_krenko(&site, &conn, &temp), 0);
    assert_eq!(site.asked(), [KRENKO]);
}

/// What people keep in a sideboard isn't in the deck.
#[test]
fn a_sideboard_is_set_aside() {
    let conn = user();
    let temp = TempStore::new();
    let text = krenko("", 99)
        + "\nSideboard\n1 Counterspell\n1 Some New Card\n\nMaybeboard\n1 Llanowar Elves\n";
    let site = Fake::default().with(KRENKO, 1, 0, text);
    assert_eq!(search_krenko(&site, &conn, &temp), 1);
    let text = temp.open().text(1).unwrap().unwrap();
    let (deck, report) =
        crate::decks::import_text(&conn, Some("Mine"), &text, Some(FORMAT)).unwrap();
    assert_eq!(report.cards_added, 102);
    assert_eq!(crate::decks::check_legality(&conn, &deck.id).unwrap(), []);
    let list = crate::decks::deck(&conn, &deck.id).unwrap().unwrap();
    assert_eq!(list.count(crate::model::Board::Maybe), 2);
}

/// Goblins and an Elf, with what's needed to tell them apart.
fn goblins_and_an_elf(conn: &Connection) {
    conn.execute_batch(
        "UPDATE cards SET edhrec_rank = 1000;
         UPDATE cards SET oracle_text = 'Tap ten untapped Elves you control' WHERE id = 'lathril';
         UPDATE cards SET oracle_text = 'Goblins you control have haste' WHERE id = 'krenko';",
    )
    .unwrap();
}

#[test]
fn the_commanders_are_those_there_are() {
    let conn = user();
    own(&conn, &[("lathril", 1), ("elf", 1), ("krenko", 2)]);
    let of = |group: Option<&str>| commanders(&conn, &Pool::load(&conn, group).unwrap()).unwrap();
    assert_eq!(of(None), [KRENKO, LATHRIL], "by name");
    let bulk = groups::create(&conn, "Bulk", Kind::Owned).unwrap();
    assert_eq!(of(Some(&bulk.id)), [""; 0]);
    groups::add(&conn, &bulk.id, &Slot::new("lathril"), 1).unwrap();
    assert_eq!(of(Some(&bulk.id)), [LATHRIL]);
    own(&conn, &[("krenko", -2)]);
    assert_eq!(of(None), [LATHRIL]);
    conn.execute("UPDATE cards SET legal_formats = 0", [])
        .unwrap();
    assert_eq!(of(None), [""; 0], "one that's banned can't lead a deck");
}

/// A pool of the collection with one of each of these cards, by number.
fn numbered(cards: std::ops::Range<u32>) -> Pool {
    let copies: HashMap<String, u32> = cards.map(|i| (format!("card {i}"), 1)).collect();
    Pool {
        group: None,
        collection: copies.clone(),
        copies,
    }
}

#[test]
fn decks_found_for_other_cards_are_not_shown() {
    let conn = user();
    let temp = TempStore::new();
    let site = Fake::default().with(KRENKO, 1, 0, krenko("1 Goblin Guide", 98));
    let of = |pool: &Pool| {
        let found = matches(&conn, &temp.open(), pool, MARKET).unwrap();
        (ids(&found.decks), found.outdated)
    };
    let search = |pool: &Pool| {
        let mut search = Search::led_by(&site, temp.open(), &conn, pool.clone(), KRENKO).unwrap();
        run(&mut search, &conn).unwrap();
        search.progress().found
    };
    let had = numbered(0..200);
    assert_eq!(of(&had), (vec![], false), "nobody looked yet");
    assert_eq!(search(&had), 1);
    assert_eq!(search(&had), 0, "they're not new again");
    assert_eq!(of(&had), (vec![1], false));

    // Some that came or went are no reason to start over.
    assert_eq!(of(&numbered(0..220)), (vec![1], false));
    assert_eq!(of(&numbered(20..200)), (vec![1], false));
    let has = numbered(100..300);
    assert_eq!(of(&has), (vec![], true));
    assert_eq!(of(&had), (vec![1], false), "until there's a search");

    // Those that go with the new ones too don't have to be read again.
    site.asked();
    assert_eq!(search(&has), 1);
    assert_eq!(site.asked(), [KRENKO]);
    assert_eq!(of(&has), (vec![1], false));
    assert_eq!(of(&had), (vec![], true));

    // Those that don't are gone.
    let site = Fake::default();
    let mut search = Search::led_by(&site, temp.open(), &conn, had.clone(), KRENKO).unwrap();
    run(&mut search, &conn).unwrap();
    assert_eq!(of(&had), (vec![], false));
}

#[test]
fn a_few_cards_can_change_in_a_small_group() {
    let temp = TempStore::new();
    let store = temp.open();
    store.search_with(&numbered(0..12)).unwrap();
    assert!(!store.outdated(&numbered(5..17)).unwrap());
    assert!(store.outdated(&numbered(6..18)).unwrap());
}

#[test]
fn a_search_that_cannot_start_keeps_what_was_found() {
    let conn = user();
    let temp = TempStore::new();
    let mut site = Fake::default().with(KRENKO, 1, 0, krenko("1 Goblin Guide", 98));
    let had = numbered(0..200);
    let mut search = Search::led_by(&site, temp.open(), &conn, had.clone(), KRENKO).unwrap();
    run(&mut search, &conn).unwrap();
    site.patience = Some(0);
    site.asked();
    let others = numbered(200..400);
    let mut search = Search::led_by(&site, temp.open(), &conn, others, KRENKO).unwrap();
    run(&mut search, &conn).unwrap_err();
    assert_eq!(ids(&found(&conn, &temp, &had)), [1]);
}

#[test]
fn the_cards_with_the_most_to_go_with_them_are_looked_for() {
    let conn = user();
    let temp = TempStore::new();
    goblins_and_an_elf(&conn);
    own(
        &conn,
        &[("krenko", 1), ("guide", 1), ("elf", 1), ("mountain", 9)],
    );
    let site = Fake::default();
    assert_eq!(search(&site, &conn, &temp), 0);
    let asked = site.asked();
    assert_eq!(asked.len(), 3, "not for basic lands: {asked:?}");
    assert_eq!(asked[2], "Llanowar Elves");

    // Only for those that weren't yet, until there are none.
    own(&conn, &[("bolt-m10", 1)]);
    search(&site, &conn, &temp);
    assert_eq!(site.asked(), ["Lightning Bolt"]);
    search(&site, &conn, &temp);
    assert_eq!(site.asked().len(), 4);
}

#[test]
fn only_promising_decks_are_read() {
    let conn = user();
    let temp = TempStore::new();
    goblins_and_an_elf(&conn);
    // What isn't there is seldom played.
    conn.execute(
        "UPDATE cards SET edhrec_rank = 9000 WHERE name = 'Lightning Bolt'",
        [],
    )
    .unwrap();
    own(&conn, &[("krenko", 1), ("guide", 1)]);
    let deck = krenko("1 Goblin Guide", 98);
    let mut site = Fake::default()
        .with(KRENKO, 1, 5_000, deck.clone())
        .with(KRENKO, 2, 9_000, deck.clone())
        .with(KRENKO, 3, 5_000, deck.clone())
        .with(KRENKO, 4, 5_000, deck.clone())
        .with(KRENKO, 5, 5_000, deck.clone())
        .with("Goblin Guide", 3, 5_000, deck);
    let listed = site.listed.get_mut(KRENKO).unwrap();
    // One in colors there's nothing of, however popular, and one that says
    // it's about what there is.
    listed[1].colors = G;
    listed[3].tags = vec!["Aggro".into(), "Goblins".into()];
    assert_eq!(search(&site, &conn, &temp), 4);
    let asked = site.asked();
    assert!(!asked.contains(&"2".into()), "{asked:?}");
    let first = asked.iter().position(|a| a == KRENKO).unwrap();
    assert_eq!(asked[first + 1], "4", "{asked:?}");
    // Nor when it's all that's left.
    assert_eq!(search(&site, &conn, &temp), 0);
    assert_eq!(site.asked().len(), 2, "only the lists");

    let odds = odds::Odds::new(&conn, &Pool::load(&conn, None).unwrap()).unwrap();
    let deck = &site.listed[KRENKO][0];
    assert!(odds.promise(deck, 2) > odds.promise(deck, 1));
}

/// Both faces of a card can be Goblins.
#[test]
fn a_type_on_both_faces_counts_once() {
    let promise = |type_line: &str| {
        let conn = user();
        goblins_and_an_elf(&conn);
        conn.execute(
            "UPDATE cards SET type_line = ?1 WHERE id = 'guide'",
            [type_line],
        )
        .unwrap();
        own(&conn, &[("guide", 1)]);
        let mut site = Fake::default().with(KRENKO, 1, 5_000, "");
        let mut deck = site.listed.remove(KRENKO).unwrap().remove(0);
        deck.tags = vec!["Goblins".into()];
        let pool = Pool::load(&conn, None).unwrap();
        odds::Odds::new(&conn, &pool).unwrap().promise(&deck, 1)
    };
    assert_eq!(
        promise("Creature — Goblin Scout // Creature — Goblin Scout"),
        promise("Creature — Goblin Scout")
    );
}

#[test]
fn every_promising_deck_is_read() {
    let conn = user();
    let temp = TempStore::new();
    goblins_and_an_elf(&conn);
    own(&conn, &[("krenko", 1), ("guide", 1)]);
    let mut site = Fake::default();
    for id in 0..60 {
        site = site.with(KRENKO, id, 5_000, krenko("1 Goblin Guide", 98));
    }
    let mut search =
        Search::new(&site, temp.open(), &conn, Pool::load(&conn, None).unwrap()).unwrap();
    while search.progress().nth < 2 {
        assert!(search.step(&conn).unwrap());
    }
    let progress = search.progress();
    assert!(progress.to_read >= 54, "{progress:?}");
    run(&mut search, &conn).unwrap();
    let progress = search.progress();
    assert_eq!((progress.found, progress.to_read), (60, 0));

    let temp = TempStore::new();
    assert_eq!(search_krenko(&site, &conn, &temp), 60, "of a commander too");
}

#[test]
fn popular_decks_have_a_head_start() {
    let conn = user();
    let temp = TempStore::new();
    let copies = HashMap::from([("mine".to_string(), 100)]);
    let pool = Pool {
        group: None,
        collection: copies.clone(),
        copies,
    };
    let store_deck = {
        let (store, pool) = (temp.open(), pool.clone());
        move |id, (views, likes, comments), have: u32| {
            let card = |oracle: String, quantity| store::Card {
                oracle_id: oracle,
                card_id: "krenko".into(),
                quantity,
                commander: false,
                basic: false,
            };
            let listing = Listing {
                id,
                name: format!("Deck {id}"),
                owner: "someone".into(),
                views,
                comments,
                size: 100,
                colors: R,
                tags: Vec::new(),
            };
            let cards = [card("mine".into(), have), card("not".into(), 100 - have)];
            store.put(&listing, likes, "", &cards).unwrap();
            assert!(store.find(&pool, id).unwrap());
        }
    };
    store_deck(1, (100, 0, 0), 60);
    store_deck(2, (10_000, 0, 0), 55);
    store_deck(3, (10_000, 0, 0), 45);
    store_deck(4, (100, 9, 1), 54);
    let found = found(&conn, &temp, &pool);
    assert_eq!(ids(&found), [2, 4, 1, 3]);
    let liked = &found[1];
    assert_eq!((liked.views, liked.likes, liked.comments), (100, 9, 1));
}

#[test]
fn types_are_told_from_their_plurals() {
    let types: HashMap<String, usize> = ["Elf", "Goblin", "Dwarf", "Human", "Ally", "Sphinx"]
        .iter()
        .enumerate()
        .map(|(i, t)| (t.to_string(), i))
        .collect();
    let theme = |text| {
        let mut found: Vec<usize> = super::odds::theme(text, &types).into_iter().collect();
        found.sort();
        found
    };
    assert_eq!(theme("Other Elves you control, and Goblins."), [0, 1]);
    assert_eq!(theme("Dwarves, Allies or a Sphinx"), [2, 4, 5]);
    assert_eq!(theme("Draw a card. An elf's ear."), [0; 0]);
}

#[test]
fn a_busy_site_is_left_alone() {
    let conn = user();
    let temp = TempStore::new();
    let mut site =
        Fake::default()
            .with(KRENKO, 1, 2, krenko("", 99))
            .with(KRENKO, 2, 1, krenko("", 99));
    site.patience = Some(2);
    let mut search = for_krenko(&site, &conn, &temp);
    assert!(matches!(
        run(&mut search, &conn),
        Err(Error::Site(SiteError::Busy(_)))
    ));
    assert_eq!(site.asked().len(), 3);
    // What it had said by then is kept.
    let pool = Pool::load(&conn, None).unwrap();
    assert_eq!(found(&conn, &temp, &pool).len(), 1);

    let mut search = for_krenko(&site, &conn, &temp);
    let refused = run(&mut search, &conn).unwrap_err();
    assert!(matches!(refused, Error::Wait(1..=5)), "{refused}");
    assert_eq!(site.asked(), [""; 0]);

    temp.open()
        .connection()
        .execute("UPDATE waits SET until = 0", [])
        .unwrap();
    assert_eq!(search_krenko(&site, &conn, &temp), 1);
}

#[test]
fn old_decks_are_forgotten() {
    let conn = user();
    let temp = TempStore::new();
    let site = Fake::default().with(KRENKO, 1, 0, krenko("", 99));
    search_krenko(&site, &conn, &temp);
    let count = |table: &str| -> i64 {
        (temp.open().connection())
            .query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r.get(0))
            .unwrap()
    };
    assert_eq!((count("decks"), count("cards")), (1, 2));
    temp.open()
        .connection()
        .execute("UPDATE decks SET read_at = 0", [])
        .unwrap();
    assert_eq!((count("decks"), count("cards")), (0, 0));
}

/// `cargo test --release -p scrollrack-core -- --ignored --nocapture every_card`
#[test]
#[ignore = "needs the real catalog, and measures"]
fn every_card_there_is() {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../data/scrollrack.sqlite");
    let conn = crate::db::open_read_only(path).unwrap();
    let copies: HashMap<String, u32> = conn
        .prepare("SELECT DISTINCT coalesce(oracle_id, id), 1 FROM cards")
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    let pool = Pool {
        group: None,
        collection: copies.clone(),
        copies,
    };
    let start = std::time::Instant::now();
    let odds = odds::Odds::new(&conn, &pool).unwrap();
    println!("read in {:.0?}", start.elapsed());
    let start = std::time::Instant::now();
    let picks = odds.picks(&std::collections::HashSet::new(), 6);
    println!("picked {picks:?} in {:.0?}", start.elapsed());
    assert_eq!(picks.len(), 6);
}
