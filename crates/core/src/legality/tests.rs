use rusqlite::{Connection, params};

use super::*;
use crate::db;
use crate::model::color::{B, G, R, U, W};

// ---------------------------------------------------------------------------
// Fixtures

/// Legal in every format unless a test says otherwise.
const ALL_FORMATS: u32 = (1 << format::ALL.len()) - 1;

fn bits(formats: &[&str]) -> u32 {
    formats.iter().map(|f| format::bit(f).unwrap()).sum()
}

fn id(name: &str) -> String {
    text::fold(name)
}

fn oracle(name: &str) -> String {
    format!("o-{}", text::fold(name))
}

/// A printing whose id is the folded name and whose Oracle id is `o-` + it.
/// `text` is both the full and the plain Oracle text unless a test updates
/// `oracle_text_plain`.
fn add(conn: &Connection, name: &str, type_line: &str, text: &str, identity: u8) {
    add_printing(conn, &id(name), name, type_line, text, identity);
}

fn add_printing(
    conn: &Connection,
    printing: &str,
    name: &str,
    type_line: &str,
    text: &str,
    identity: u8,
) {
    conn.execute(
        "INSERT INTO cards (id, oracle_id, name, name_folded, lang, layout, type_line,
                            oracle_text, oracle_text_plain, color_identity, colors,
                            legal_formats, set_code, set_name, collector_number, rarity,
                            released_at)
         VALUES (?1, ?2, ?3, ?4, 'en', 'normal', ?5, ?6, ?6, ?7, ?7, ?8, 'tst', 'Test', ?1,
                 'common', '2020-01-01')",
        params![
            printing,
            oracle(name),
            name,
            text::fold(name),
            type_line,
            text,
            identity,
            ALL_FORMATS
        ],
    )
    .unwrap();
}

fn set(conn: &Connection, name: &str, assignments: &str) {
    let n = conn
        .execute(
            &format!("UPDATE cards SET {assignments} WHERE oracle_id = ?1"),
            [oracle(name)],
        )
        .unwrap();
    assert!(n > 0, "no card {name}");
}

fn ban(conn: &Connection, name: &str, formats: &[&str]) {
    let b = bits(formats);
    set(
        conn,
        name,
        &format!("banned_formats = {b}, legal_formats = legal_formats & ~{b}"),
    );
}

fn restrict(conn: &Connection, name: &str, formats: &[&str]) {
    let b = bits(formats);
    set(
        conn,
        name,
        &format!("restricted_formats = {b}, legal_formats = legal_formats & ~{b}"),
    );
}

fn not_legal(conn: &Connection, name: &str, formats: &[&str]) {
    let b = bits(formats);
    set(conn, name, &format!("legal_formats = legal_formats & ~{b}"));
}

fn entry(board: Board, name: &str, quantity: u32) -> Entry {
    Entry {
        board,
        card_id: id(name),
        oracle_id: oracle(name),
        quantity,
    }
}

fn main(name: &str, n: u32) -> Entry {
    entry(Board::Main, name, n)
}

fn side(name: &str, n: u32) -> Entry {
    entry(Board::Sideboard, name, n)
}

fn cmdr(name: &str) -> Entry {
    entry(Board::Commander, name, 1)
}

fn kinds(issues: &[Issue]) -> Vec<IssueKind> {
    issues.iter().map(|i| i.kind.clone()).collect()
}

/// A catalog with the cards most tests use.
fn catalog() -> Connection {
    let conn = db::open_in_memory().unwrap();
    add(
        &conn,
        "Mountain",
        "Basic Land — Mountain",
        "({T}: Add {R}.)",
        R,
    );
    add(&conn, "Island", "Basic Land — Island", "({T}: Add {U}.)", U);
    add(&conn, "Forest", "Basic Land — Forest", "({T}: Add {G}.)", G);
    add(
        &conn,
        "Snow-Covered Island",
        "Basic Snow Land — Island",
        "",
        U,
    );
    add(&conn, "Wastes", "Basic Land", "{T}: Add {C}.", 0);
    add(
        &conn,
        "Lightning Bolt",
        "Instant",
        "Lightning Bolt deals 3 damage to any target.",
        R,
    );
    add(&conn, "Counterspell", "Instant", "Counter target spell.", U);
    add(&conn, "Sol Ring", "Artifact", "{T}: Add {C}{C}.", 0);
    add(
        &conn,
        "Krenko, Mob Boss",
        "Legendary Creature — Goblin Warrior",
        "{T}: Create X 1/1 red Goblin creature tokens.",
        R,
    );
    set(&conn, "Krenko, Mob Boss", "cmc = 4, power = '3'");
    add(&conn, "Goblin Guide", "Creature — Goblin Scout", "Haste", R);
    set(&conn, "Goblin Guide", "cmc = 1, power = '2'");
    conn
}

/// Main deck of `n` Mountains plus extra entries.
fn with_mountains(n: u32, extra: Vec<Entry>) -> Vec<Entry> {
    let mut deck = vec![main("Mountain", n)];
    deck.extend(extra);
    deck
}

// ---------------------------------------------------------------------------
// Rules

#[test]
fn every_format_has_rules() {
    for f in format::ALL {
        let r = rules(f).unwrap_or_else(|| panic!("no rules for {f}"));
        assert_eq!(r.format, *f);
        assert!(r.max_copies == 1 || r.max_copies == 4, "{f}");
        if r.commander.is_some() {
            assert_eq!(r.max_main, Some(r.min_main), "{f}");
            assert_eq!(r.max_copies, 1, "{f}");
        }
    }
    assert_eq!(rules("nope"), None);
    assert_eq!(rules("MODERN").unwrap().format, "modern");
}

#[test]
fn rule_values() {
    let modern = rules("modern").unwrap();
    assert_eq!(
        modern,
        FormatRules {
            format: "modern",
            min_main: 60,
            max_main: None,
            max_sideboard: Some(15),
            max_copies: 4,
            commander: None,
        }
    );
    for f in [
        "standard",
        "future",
        "historic",
        "timeless",
        "pioneer",
        "legacy",
        "vintage",
        "pauper",
        "penny",
        "alchemy",
        "oldschool",
        "premodern",
    ] {
        assert_eq!(
            rules(f).unwrap(),
            FormatRules {
                format: rules(f).unwrap().format,
                ..modern.clone()
            }
        );
    }
    let g = rules("gladiator").unwrap();
    assert_eq!(
        (g.min_main, g.max_main, g.max_copies, g.commander),
        (100, Some(100), 1, None)
    );
    for f in ["commander", "duel", "paupercommander", "predh"] {
        let r = rules(f).unwrap();
        assert_eq!((r.min_main, r.max_sideboard), (100, Some(0)), "{f}");
        assert_eq!(r.commander, Some(CommanderStyle::Commander), "{f}");
    }
    assert_eq!(
        rules("brawl").unwrap().commander,
        Some(CommanderStyle::Brawl)
    );
    assert_eq!(rules("brawl").unwrap().min_main, 100);
    assert_eq!(
        rules("competitivebrawl").unwrap().commander,
        Some(CommanderStyle::Brawl)
    );
    assert_eq!(rules("standardbrawl").unwrap().min_main, 60);
    let o = rules("oathbreaker").unwrap();
    assert_eq!(
        (o.min_main, o.commander),
        (60, Some(CommanderStyle::Oathbreaker))
    );
    let t = rules("tlr").unwrap();
    assert_eq!(
        (t.min_main, t.max_main, t.max_sideboard),
        (50, Some(50), Some(10))
    );
    assert_eq!(max_mana_value("tlr"), Some(3));
    assert_eq!(max_mana_value("commander"), None);
}

#[test]
fn unknown_format_is_an_error() {
    let conn = catalog();
    assert!(matches!(
        check(&conn, "nope", &[]),
        Err(Error::UnknownFormat(f)) if f == "nope"
    ));
}

#[test]
fn copy_rule_text() {
    let named = |t: &str| copy_rule_from_text(t);
    assert_eq!(
        named("A deck can have any number of cards named Relentless Rats."),
        CopyRule::Unlimited
    );
    assert_eq!(
        named("A deck can have up to seven cards named Seven Dwarves."),
        CopyRule::UpTo(7)
    );
    assert_eq!(
        named("A deck can have up to nine cards named Nazgûl."),
        CopyRule::UpTo(9)
    );
    assert_eq!(
        named("A deck can have only one card named Once More with Feeling."),
        CopyRule::UpTo(1)
    );
    assert_eq!(
        named("Megalegendary (Your deck can have only one copy of this card.)"),
        CopyRule::UpTo(1)
    );
    assert_eq!(
        named("A deck can have up to 12 cards named X."),
        CopyRule::UpTo(12)
    );
    assert_eq!(named("Draw a card."), CopyRule::Format);
    assert_eq!(
        named("Your deck can have up to lots of cards."),
        CopyRule::Format
    );
    assert_eq!(number_word("twenty"), Some(20));
    assert_eq!(number_word("many"), None);
}

#[test]
fn color_names_read_naturally() {
    assert_eq!(color_names(0), "colorless");
    assert_eq!(color_names(R), "red");
    assert_eq!(color_names(W | U), "white and blue");
    assert_eq!(
        color_names(W | U | B | R | G),
        "white, blue, black, red and green"
    );
}

// ---------------------------------------------------------------------------
// 60-card formats

#[test]
fn legal_modern_deck_is_clean() {
    let conn = catalog();
    let deck = with_mountains(
        52,
        vec![
            main("Lightning Bolt", 4),
            main("Goblin Guide", 4),
            side("Counterspell", 4),
            side("Island", 11),
            entry(Board::Maybe, "Sol Ring", 1),
        ],
    );
    assert_eq!(check(&conn, "modern", &deck).unwrap(), vec![]);
    // Case-insensitive format key.
    assert_eq!(check(&conn, "Modern", &deck).unwrap(), vec![]);
}

#[test]
fn deck_and_sideboard_size() {
    let conn = catalog();
    let deck = with_mountains(55, vec![side("Mountain", 16)]);
    let issues = check(&conn, "modern", &deck).unwrap();
    assert_eq!(
        kinds(&issues),
        [
            IssueKind::TooFewCards { count: 55, min: 60 },
            IssueKind::SideboardTooLarge { count: 16, max: 15 },
        ]
    );
    assert_eq!(
        issues[0].message,
        "The main deck has 55 cards; Modern decks need at least 60."
    );
    assert_eq!(
        issues[1].message,
        "The sideboard has 16 cards; Modern allows at most 15."
    );
    assert_eq!(issues[0].card_id, None);
    // No upper limit on 60-card decks.
    assert_eq!(
        check(&conn, "modern", &with_mountains(250, vec![])).unwrap(),
        vec![]
    );
}

#[test]
fn copies_count_across_printings_and_boards() {
    let conn = catalog();
    add_printing(&conn, "bolt-2", "Lightning Bolt", "Instant", "", R);
    let deck = with_mountains(
        56,
        vec![
            main("Lightning Bolt", 3),
            Entry {
                board: Board::Main,
                card_id: "bolt-2".into(),
                oracle_id: oracle("Lightning Bolt"),
                quantity: 1,
            },
            side("Lightning Bolt", 1),
        ],
    );
    let issues = check(&conn, "modern", &deck).unwrap();
    assert_eq!(
        kinds(&issues),
        [IssueKind::TooManyCopies { count: 5, max: 4 }]
    );
    let i = &issues[0];
    assert_eq!(i.card_id.as_deref(), Some("lightningbolt"), "first entry");
    assert_eq!(i.oracle_id.as_deref(), Some("o-lightningbolt"));
    assert_eq!(i.card_name.as_deref(), Some("Lightning Bolt"));
    assert_eq!(
        i.message,
        "Modern allows at most 4 copies of Lightning Bolt (this deck has 5)."
    );
}

#[test]
fn basic_lands_and_named_exceptions() {
    let conn = catalog();
    add(
        &conn,
        "Relentless Rats",
        "Creature — Rat",
        "A deck can have any number of cards named Relentless Rats.",
        B,
    );
    add(
        &conn,
        "Seven Dwarves",
        "Creature — Dwarf",
        "A deck can have up to seven cards named Seven Dwarves.",
        R,
    );
    add(
        &conn,
        "Nazgûl",
        "Creature — Wraith Knight",
        "A deck can have up to nine cards named Nazgûl.",
        B,
    );
    let deck = vec![
        main("Mountain", 10),
        main("Snow-Covered Island", 10),
        main("Wastes", 10),
        main("Relentless Rats", 14),
        main("Seven Dwarves", 7),
        main("Nazgûl", 9),
    ];
    assert_eq!(check(&conn, "legacy", &deck).unwrap(), vec![]);

    let deck = vec![
        main("Mountain", 40),
        main("Seven Dwarves", 8),
        main("Nazgûl", 10),
        main("Relentless Rats", 2),
    ];
    let issues = check(&conn, "legacy", &deck).unwrap();
    assert_eq!(
        kinds(&issues),
        [
            IssueKind::TooManyCopies { count: 8, max: 7 },
            IssueKind::TooManyCopies { count: 10, max: 9 },
        ]
    );
    assert_eq!(
        issues[0].message,
        "A deck can have at most 7 cards named Seven Dwarves (this one has 8)."
    );
}

#[test]
fn banned_not_legal_and_restricted() {
    let conn = catalog();
    ban(&conn, "Lightning Bolt", &["modern"]);
    not_legal(&conn, "Counterspell", &["modern", "vintage"]);
    let deck = with_mountains(50, vec![main("Lightning Bolt", 6), main("Counterspell", 4)]);
    let issues = check(&conn, "modern", &deck).unwrap();
    // Copy limits aren't reported for cards that must go anyway.
    assert_eq!(kinds(&issues), [IssueKind::Banned, IssueKind::NotLegal]);
    assert_eq!(issues[0].message, "Lightning Bolt is banned in Modern.");
    assert_eq!(issues[1].message, "Counterspell is not legal in Modern.");

    restrict(&conn, "Sol Ring", &["vintage"]);
    let one = with_mountains(59, vec![main("Sol Ring", 1)]);
    assert_eq!(check(&conn, "vintage", &one).unwrap(), vec![]);
    let two = with_mountains(59, vec![main("Sol Ring", 1), side("Sol Ring", 1)]);
    let issues = check(&conn, "vintage", &two).unwrap();
    assert_eq!(kinds(&issues), [IssueKind::Restricted { count: 2 }]);
    assert_eq!(
        issues[0].message,
        "Sol Ring is restricted in Vintage: a deck can have only one copy (this one has 2)."
    );
}

#[test]
fn maybe_board_is_ignored() {
    let conn = catalog();
    ban(&conn, "Lightning Bolt", &["modern"]);
    let deck = with_mountains(
        60,
        vec![
            entry(Board::Maybe, "Lightning Bolt", 9),
            entry(Board::Maybe, "Mountain", 100),
            Entry {
                board: Board::Maybe,
                card_id: "missing".into(),
                oracle_id: "missing".into(),
                quantity: 1,
            },
        ],
    );
    assert_eq!(check(&conn, "modern", &deck).unwrap(), vec![]);
}

#[test]
fn unknown_cards_and_missing_printings() {
    let conn = catalog();
    ban(&conn, "Lightning Bolt", &["modern"]);
    let deck = with_mountains(
        56,
        vec![
            Entry {
                board: Board::Main,
                card_id: "gone".into(),
                oracle_id: "o-gone".into(),
                quantity: 2,
            },
            // The printing is gone, but the Oracle card isn't.
            Entry {
                board: Board::Main,
                card_id: "old-bolt".into(),
                oracle_id: oracle("Lightning Bolt"),
                quantity: 2,
            },
        ],
    );
    let issues = check(&conn, "modern", &deck).unwrap();
    assert_eq!(kinds(&issues), [IssueKind::UnknownCard, IssueKind::Banned]);
    assert_eq!(issues[0].card_id.as_deref(), Some("gone"));
    assert_eq!(issues[0].oracle_id.as_deref(), Some("o-gone"));
    assert_eq!(issues[0].card_name, None);
    assert!(issues[0].message.contains("gone"), "{}", issues[0].message);
    assert_eq!(issues[1].card_id.as_deref(), Some("old-bolt"));
    assert_eq!(issues[1].card_name.as_deref(), Some("Lightning Bolt"));
    // Unknown cards still count toward the deck size: 60 here.
}

#[test]
fn commander_board_outside_commander_formats() {
    let conn = catalog();
    let deck = with_mountains(60, vec![cmdr("Krenko, Mob Boss")]);
    let issues = check(&conn, "modern", &deck).unwrap();
    assert_eq!(kinds(&issues), [IssueKind::UnexpectedCommander]);
    assert_eq!(
        issues[0].message,
        "Modern decks don't have commanders; move Krenko, Mob Boss to the main deck."
    );
    assert_eq!(issues[0].card_name.as_deref(), Some("Krenko, Mob Boss"));
}

#[test]
fn companions_in_constructed() {
    let conn = catalog();
    add(
        &conn,
        "Lurrus of the Dream-Den",
        "Legendary Creature — Cat Nightmare",
        "Companion — Each permanent card in your starting deck has mana value 2 or less.",
        W | B,
    );
    set(
        &conn,
        "Lurrus of the Dream-Den",
        r#"keywords = '["Lifelink","Companion"]'"#,
    );
    add(
        &conn,
        "Jegantha, the Wellspring",
        "Legendary Creature — Elemental Elk",
        "Companion — No card in your starting deck has more than one of the same mana symbol in its mana cost.",
        R | G,
    );
    set(
        &conn,
        "Jegantha, the Wellspring",
        r#"keywords = '["Companion"]'"#,
    );

    let ok = with_mountains(
        60,
        vec![
            side("Island", 14),
            entry(Board::Companion, "Lurrus of the Dream-Den", 1),
        ],
    );
    assert_eq!(check(&conn, "legacy", &ok).unwrap(), vec![]);

    // The companion counts toward the 15-card sideboard.
    let full = with_mountains(
        60,
        vec![
            side("Island", 15),
            entry(Board::Companion, "Lurrus of the Dream-Den", 1),
        ],
    );
    let issues = check(&conn, "legacy", &full).unwrap();
    assert_eq!(
        kinds(&issues),
        [IssueKind::SideboardTooLarge { count: 16, max: 15 }]
    );
    assert_eq!(
        issues[0].message,
        "The sideboard has 16 cards (companion included); Legacy allows at most 15."
    );

    let bad = with_mountains(
        60,
        vec![
            entry(Board::Companion, "Lurrus of the Dream-Den", 1),
            entry(Board::Companion, "Jegantha, the Wellspring", 1),
            entry(Board::Companion, "Lightning Bolt", 1),
        ],
    );
    let issues = check(&conn, "legacy", &bad).unwrap();
    assert_eq!(
        kinds(&issues),
        [IssueKind::InvalidCompanion, IssueKind::InvalidCompanion]
    );
    assert_eq!(issues[0].card_id, None);
    assert_eq!(
        issues[0].message,
        "A deck can have only one companion (this one has 3)."
    );
    assert_eq!(issues[1].card_name.as_deref(), Some("Lightning Bolt"));

    // Companion copies count with the deck's.
    let dup = with_mountains(
        56,
        vec![
            main("Lurrus of the Dream-Den", 4),
            entry(Board::Companion, "Lurrus of the Dream-Den", 1),
        ],
    );
    let issues = check(&conn, "legacy", &dup).unwrap();
    assert_eq!(
        kinds(&issues),
        [IssueKind::TooManyCopies { count: 5, max: 4 }]
    );
}

#[test]
fn gladiator_is_a_hundred_card_singleton() {
    let conn = catalog();
    let deck = with_mountains(98, vec![main("Lightning Bolt", 1), main("Goblin Guide", 1)]);
    assert_eq!(check(&conn, "gladiator", &deck).unwrap(), vec![]);
    let deck = with_mountains(98, vec![main("Lightning Bolt", 2), side("Goblin Guide", 1)]);
    let issues = check(&conn, "gladiator", &deck).unwrap();
    assert_eq!(
        kinds(&issues),
        [
            IssueKind::SideboardTooLarge { count: 1, max: 0 },
            IssueKind::TooManyCopies { count: 2, max: 1 },
        ]
    );
    assert_eq!(
        issues[0].message,
        "Gladiator decks have no sideboard (this one has 1 card)."
    );
    assert_eq!(
        issues[1].message,
        "Gladiator is a singleton format: Lightning Bolt appears 2 times."
    );
    let issues = check(&conn, "gladiator", &with_mountains(101, vec![])).unwrap();
    assert_eq!(
        kinds(&issues),
        [IssueKind::TooManyCards {
            count: 101,
            max: 100
        }]
    );
    assert_eq!(
        issues[0].message,
        "The main deck has 101 cards; Gladiator decks need exactly 100."
    );
}

// ---------------------------------------------------------------------------
// Commander

#[test]
fn legal_commander_deck_is_clean() {
    let conn = catalog();
    let deck = vec![
        cmdr("Krenko, Mob Boss"),
        main("Sol Ring", 1),
        main("Lightning Bolt", 1),
        main("Goblin Guide", 1),
        main("Mountain", 96),
    ];
    assert_eq!(check(&conn, "commander", &deck).unwrap(), vec![]);
}

#[test]
fn commander_deck_size_and_sideboard() {
    let conn = catalog();
    let deck = vec![
        cmdr("Krenko, Mob Boss"),
        main("Mountain", 97),
        side("Sol Ring", 1),
        side("Goblin Guide", 1),
    ];
    let issues = check(&conn, "commander", &deck).unwrap();
    assert_eq!(
        kinds(&issues),
        [
            IssueKind::TooFewCards {
                count: 98,
                min: 100
            },
            IssueKind::SideboardTooLarge { count: 2, max: 0 },
        ]
    );
    assert_eq!(
        issues[0].message,
        "The deck has 98 cards (commander included); Commander decks need exactly 100."
    );
    assert_eq!(
        issues[1].message,
        "Commander decks have no sideboard (this one has 2 cards)."
    );
    let issues = check(
        &conn,
        "commander",
        &[cmdr("Krenko, Mob Boss"), main("Mountain", 100)],
    )
    .unwrap();
    assert_eq!(
        kinds(&issues),
        [IssueKind::TooManyCards {
            count: 101,
            max: 100
        }]
    );
}

#[test]
fn singleton_counts_commander_and_printings() {
    let conn = catalog();
    add_printing(&conn, "sol-2", "Sol Ring", "Artifact", "", 0);
    let deck = vec![
        cmdr("Krenko, Mob Boss"),
        main("Krenko, Mob Boss", 1),
        main("Sol Ring", 1),
        Entry {
            board: Board::Main,
            card_id: "sol-2".into(),
            oracle_id: oracle("Sol Ring"),
            quantity: 1,
        },
        main("Mountain", 96),
    ];
    let issues = check(&conn, "commander", &deck).unwrap();
    assert_eq!(
        kinds(&issues),
        [
            IssueKind::TooManyCopies { count: 2, max: 1 },
            IssueKind::TooManyCopies { count: 2, max: 1 },
        ]
    );
    assert_eq!(issues[0].card_name.as_deref(), Some("Krenko, Mob Boss"));
    assert_eq!(issues[0].card_id.as_deref(), Some("krenkomobboss"));
    assert_eq!(issues[1].card_name.as_deref(), Some("Sol Ring"));
}

#[test]
fn missing_and_invalid_commanders() {
    let conn = catalog();
    let issues = check(&conn, "commander", &[main("Mountain", 100)]).unwrap();
    assert_eq!(kinds(&issues), [IssueKind::MissingCommander]);
    assert_eq!(issues[0].message, "Commander decks need a commander.");

    // Not legendary.
    let issues = check(
        &conn,
        "commander",
        &[cmdr("Goblin Guide"), main("Mountain", 99)],
    )
    .unwrap();
    assert_eq!(kinds(&issues), [IssueKind::NotACommander]);
    assert_eq!(
        issues[0].message,
        "Goblin Guide can't be your commander: Commander commanders must be a legendary creature."
    );

    // Three commanders.
    add(
        &conn,
        "Thrasios, Triton Hero",
        "Legendary Creature — Merfolk Wizard",
        "Partner",
        G | U,
    );
    add(
        &conn,
        "Tymna the Weaver",
        "Legendary Creature — Human Cleric",
        "Partner",
        W | B,
    );
    add(
        &conn,
        "Kraum, Ludevic's Opus",
        "Legendary Creature — Zombie Horror",
        "Partner",
        U | R,
    );
    let deck = vec![
        cmdr("Thrasios, Triton Hero"),
        cmdr("Tymna the Weaver"),
        cmdr("Kraum, Ludevic's Opus"),
        main("Wastes", 97),
    ];
    let issues = check(&conn, "commander", &deck).unwrap();
    assert_eq!(kinds(&issues), [IssueKind::InvalidCommanders]);
    assert_eq!(
        issues[0].message,
        "A deck can have at most two commanders (this one has 3)."
    );

    // The same commander twice.
    let deck = vec![
        entry(Board::Commander, "Krenko, Mob Boss", 2),
        main("Mountain", 98),
    ];
    let issues = check(&conn, "commander", &deck).unwrap();
    assert_eq!(
        kinds(&issues),
        [
            IssueKind::InvalidCommanders,
            IssueKind::TooManyCopies { count: 2, max: 1 }
        ]
    );
}

fn pair_deck(a: &str, b: &str) -> Vec<Entry> {
    vec![cmdr(a), cmdr(b), main("Wastes", 98)]
}

#[test]
fn commander_pairs() {
    let conn = catalog();
    add(
        &conn,
        "Thrasios, Triton Hero",
        "Legendary Creature — Merfolk Wizard",
        "Partner",
        G | U,
    );
    add(
        &conn,
        "Tymna the Weaver",
        "Legendary Creature — Human Cleric",
        "Partner",
        W | B,
    );
    add(
        &conn,
        "Pir, Imaginative Rascal",
        "Legendary Creature — Human",
        "Partner with Toothy, Imaginary Friend",
        G,
    );
    add(
        &conn,
        "Toothy, Imaginary Friend",
        "Legendary Creature — Illusion",
        "Partner with Pir, Imaginative Rascal",
        U,
    );
    add(
        &conn,
        "Sophina, Spearsage Deserter",
        "Legendary Creature — Human Soldier",
        "Menace\nPartner—Friends forever",
        W,
    );
    add(
        &conn,
        "Cecily, Haunted Mage",
        "Legendary Creature — Human Wizard",
        "Partner—Friends forever",
        U | B,
    );
    add(
        &conn,
        "Donatello, the Brains",
        "Legendary Creature — Mutant Ninja Turtle",
        "Partner—Character select",
        U,
    );
    add(
        &conn,
        "Wilson, Refined Grizzly",
        "Legendary Creature — Bear Warrior",
        "Choose a Background",
        G,
    );
    add(
        &conn,
        "Raised by Giants",
        "Legendary Enchantment — Background",
        "Commander creatures you own have base power and toughness 10/10.",
        G,
    );
    add(
        &conn,
        "Clara Oswald",
        "Legendary Creature — Human",
        "Doctor’s companion",
        0,
    );
    add(
        &conn,
        "The Tenth Doctor",
        "Legendary Creature — Time Lord Doctor",
        "Allons-y!",
        R,
    );
    add(
        &conn,
        "Susan Foreman",
        "Legendary Creature — Time Lord",
        "Doctor's companion",
        U,
    );

    for (a, b) in [
        ("Thrasios, Triton Hero", "Tymna the Weaver"),
        ("Pir, Imaginative Rascal", "Toothy, Imaginary Friend"),
        ("Sophina, Spearsage Deserter", "Cecily, Haunted Mage"),
        ("Wilson, Refined Grizzly", "Raised by Giants"),
        ("Raised by Giants", "Wilson, Refined Grizzly"),
        ("Clara Oswald", "The Tenth Doctor"),
    ] {
        assert_eq!(
            check(&conn, "commander", &pair_deck(a, b)).unwrap(),
            vec![],
            "{a} + {b}"
        );
    }
    for (a, b) in [
        ("Thrasios, Triton Hero", "Krenko, Mob Boss"),
        ("Pir, Imaginative Rascal", "Thrasios, Triton Hero"),
        ("Sophina, Spearsage Deserter", "Donatello, the Brains"),
        ("Sophina, Spearsage Deserter", "Thrasios, Triton Hero"),
        ("Thrasios, Triton Hero", "Raised by Giants"),
        // Susan is a Time Lord but not a Doctor.
        ("Clara Oswald", "Susan Foreman"),
    ] {
        let issues = check(&conn, "commander", &pair_deck(a, b)).unwrap();
        assert!(
            issues
                .iter()
                .any(|i| i.kind == IssueKind::InvalidCommanders),
            "{a} + {b}: {issues:?}"
        );
    }
    let issues = check(
        &conn,
        "commander",
        &pair_deck("Thrasios, Triton Hero", "Krenko, Mob Boss"),
    )
    .unwrap();
    assert_eq!(
        issues[0].message,
        "Thrasios, Triton Hero and Krenko, Mob Boss can't be commanders together: two \
         commanders need a pairing ability such as Partner or Choose a Background."
    );

    // A Background can't lead alone, nor beside a commander without
    // Choose a Background.
    let issues = check(
        &conn,
        "commander",
        &[cmdr("Raised by Giants"), main("Forest", 99)],
    )
    .unwrap();
    assert_eq!(kinds(&issues), [IssueKind::NotACommander]);
    assert!(
        issues[0].message.contains("Choose a Background"),
        "{}",
        issues[0].message
    );
}

#[test]
fn commander_eligibility() {
    let conn = catalog();
    add(
        &conn,
        "Chandra, Torch of Defiance",
        "Legendary Planeswalker — Chandra",
        "+1: Exile the top card.",
        R,
    );
    add(
        &conn,
        "Teferi, Temporal Archmage",
        "Legendary Planeswalker — Teferi",
        "Teferi, Temporal Archmage can be your commander.",
        U,
    );
    add(
        &conn,
        "Ransack, the Lab",
        "Sorcery",
        "Spell commander (This card can be your commander.)",
        B,
    );
    set(
        &conn,
        "Ransack, the Lab",
        "oracle_text_plain = 'Spell commander'",
    );
    add(
        &conn,
        "The Lunar Whale",
        "Legendary Artifact — Vehicle",
        "Flying",
        U,
    );
    set(&conn, "The Lunar Whale", "power = '3'");
    add(&conn, "Mox Amber", "Legendary Artifact", "", 0);
    add(
        &conn,
        "Westvale Abbey // Ormendahl, Profane Prince",
        "Land // Legendary Creature — Demon",
        "",
        0,
    );
    add(
        &conn,
        "Kytheon, Hero of Akros // Gideon, Battle-Forged",
        "Legendary Creature — Human Soldier // Legendary Planeswalker — Gideon",
        "",
        W,
    );
    let leads = |format: &str, name: &str| {
        let size = rules(format).unwrap().min_main - 1;
        check(&conn, format, &[cmdr(name), main("Wastes", size)])
            .unwrap()
            .iter()
            .all(|i| i.kind != IssueKind::NotACommander)
    };
    assert!(leads("commander", "Krenko, Mob Boss"));
    assert!(!leads("commander", "Chandra, Torch of Defiance"));
    assert!(leads("brawl", "Chandra, Torch of Defiance"));
    assert!(leads("standardbrawl", "Chandra, Torch of Defiance"));
    assert!(leads("commander", "Teferi, Temporal Archmage"));
    assert!(leads("commander", "Ransack, the Lab"));
    assert!(leads("commander", "The Lunar Whale"));
    assert!(!leads("commander", "Mox Amber"));
    assert!(!leads("commander", "Lightning Bolt"));
    // Only the front face counts.
    assert!(!leads(
        "commander",
        "Westvale Abbey // Ormendahl, Profane Prince"
    ));
    assert!(leads(
        "commander",
        "Kytheon, Hero of Akros // Gideon, Battle-Forged"
    ));

    let issues = check(&conn, "brawl", &[cmdr("Mox Amber"), main("Wastes", 99)]).unwrap();
    assert_eq!(
        issues[0].message,
        "Mox Amber can't be your commander: Brawl commanders must be a legendary creature or planeswalker."
    );
}

#[test]
fn color_identity() {
    let conn = catalog();
    add(
        &conn,
        "Kaheera, the Orphanguard",
        "Legendary Creature — Cat Beast",
        "Companion — Each creature card in your starting deck is a Cat, Elemental, Nightmare, Dinosaur, or Beast card.",
        G | W,
    );
    set(
        &conn,
        "Kaheera, the Orphanguard",
        r#"keywords = '["Companion"]'"#,
    );
    let deck = vec![
        cmdr("Krenko, Mob Boss"),
        main("Counterspell", 1),
        main("Island", 1),
        main("Sol Ring", 1),
        main("Wastes", 1),
        main("Mountain", 95),
        // Outside the 100.
        entry(Board::Companion, "Kaheera, the Orphanguard", 1),
    ];
    let issues = check(&conn, "commander", &deck).unwrap();
    assert_eq!(
        kinds(&issues),
        [
            IssueKind::OutsideColorIdentity,
            IssueKind::OutsideColorIdentity,
            IssueKind::OutsideColorIdentity,
        ]
    );
    assert_eq!(
        issues[0].message,
        "Counterspell (blue) is outside your commander's color identity (red)."
    );
    assert_eq!(issues[1].card_name.as_deref(), Some("Island"));
    assert_eq!(
        issues[2].message,
        "Kaheera, the Orphanguard (white and green) is outside your commander's color identity (red)."
    );

    // A pair's identity is the union.
    add(
        &conn,
        "Thrasios, Triton Hero",
        "Legendary Creature — Merfolk Wizard",
        "Partner",
        G | U,
    );
    add(
        &conn,
        "Kraum, Ludevic's Opus",
        "Legendary Creature — Zombie Horror",
        "Partner",
        U | R,
    );
    let deck = vec![
        cmdr("Thrasios, Triton Hero"),
        cmdr("Kraum, Ludevic's Opus"),
        main("Counterspell", 1),
        main("Lightning Bolt", 1),
        main("Forest", 96),
    ];
    assert_eq!(check(&conn, "commander", &deck).unwrap(), vec![]);

    // Without a known commander there is no identity to check.
    let deck = vec![main("Counterspell", 1), main("Mountain", 99)];
    assert_eq!(
        kinds(&check(&conn, "commander", &deck).unwrap()),
        [IssueKind::MissingCommander]
    );
}

#[test]
fn brawl_colorless_commander_takes_one_basic_type() {
    let conn = catalog();
    add(
        &conn,
        "Karn, Legacy Reforged",
        "Legendary Creature — Golem",
        "",
        0,
    );
    let deck = vec![
        cmdr("Karn, Legacy Reforged"),
        main("Mountain", 98),
        main("Sol Ring", 1),
    ];
    assert_eq!(check(&conn, "brawl", &deck).unwrap(), vec![]);
    let deck = vec![
        cmdr("Karn, Legacy Reforged"),
        main("Mountain", 97),
        main("Island", 1),
        main("Sol Ring", 1),
    ];
    let issues = check(&conn, "brawl", &deck).unwrap();
    assert_eq!(kinds(&issues), [IssueKind::OutsideColorIdentity]);
    assert_eq!(issues[0].card_name.as_deref(), Some("Island"));
    // Commander has no such exception.
    let deck = vec![cmdr("Karn, Legacy Reforged"), main("Mountain", 99)];
    let issues = check(&conn, "commander", &deck).unwrap();
    assert_eq!(kinds(&issues), [IssueKind::OutsideColorIdentity]);
}

#[test]
fn companion_in_commander() {
    let conn = catalog();
    add(
        &conn,
        "Lurrus of the Dream-Den",
        "Legendary Creature — Cat Nightmare",
        "Companion — …",
        W | B,
    );
    set(
        &conn,
        "Lurrus of the Dream-Den",
        r#"keywords = '["Companion"]'"#,
    );
    add(
        &conn,
        "Tymna the Weaver",
        "Legendary Creature — Human Cleric",
        "Partner",
        W | B,
    );
    // Outside the 100; no sideboard needed.
    let deck = vec![
        cmdr("Tymna the Weaver"),
        main("Wastes", 99),
        entry(Board::Companion, "Lurrus of the Dream-Den", 1),
    ];
    assert_eq!(check(&conn, "commander", &deck).unwrap(), vec![]);
}

// ---------------------------------------------------------------------------
// Variants

#[test]
fn restricted_means_banned_as_commander_in_duel() {
    let conn = catalog();
    restrict(&conn, "Krenko, Mob Boss", &["duel", "tlr"]);
    add(
        &conn,
        "Zada, Hedron Grinder",
        "Legendary Creature — Goblin Ally",
        "",
        R,
    );
    let as_commander = vec![cmdr("Krenko, Mob Boss"), main("Mountain", 99)];
    let issues = check(&conn, "duel", &as_commander).unwrap();
    assert_eq!(kinds(&issues), [IssueKind::NotACommander]);
    assert_eq!(
        issues[0].message,
        "Krenko, Mob Boss is banned as a commander in Duel Commander."
    );
    let in_deck = vec![
        cmdr("Zada, Hedron Grinder"),
        main("Krenko, Mob Boss", 1),
        main("Mountain", 98),
    ];
    assert_eq!(check(&conn, "duel", &in_deck).unwrap(), vec![]);
    // Still legal (and singleton) in Commander.
    assert_eq!(check(&conn, "commander", &as_commander).unwrap(), vec![]);
}

#[test]
fn pauper_commander() {
    let conn = catalog();
    // Uncommon creature: not legal as a card, fine as the commander.
    add(
        &conn,
        "Tatyova, Benthic Druid",
        "Legendary Creature — Merfolk Druid",
        "",
        G | U,
    );
    set(&conn, "Tatyova, Benthic Druid", "rarity = 'uncommon'");
    not_legal(&conn, "Tatyova, Benthic Druid", &["paupercommander"]);
    // A non-legendary uncommon creature may lead too.
    add(&conn, "Murmuring Mystic", "Creature — Human Wizard", "", U);
    set(&conn, "Murmuring Mystic", "rarity = 'uncommon'");
    not_legal(&conn, "Murmuring Mystic", &["paupercommander"]);
    // Uncommon only in a digital-only (Arena) printing: doesn't count.
    add(&conn, "Arena Hero", "Creature — Human", "", R);
    set(
        &conn,
        "Arena Hero",
        r#"rarity = 'uncommon', digital = 1, games = '["arena"]'"#,
    );
    not_legal(&conn, "Arena Hero", &["paupercommander"]);
    // ... but an MTGO one does.
    add(&conn, "Online Hero", "Creature — Human", "", R);
    set(
        &conn,
        "Online Hero",
        r#"rarity = 'uncommon', digital = 1, games = '["mtgo"]'"#,
    );
    not_legal(&conn, "Online Hero", &["paupercommander"]);
    // Rare legendary.
    not_legal(&conn, "Krenko, Mob Boss", &["paupercommander"]);

    let deck = |c: &str, filler: &str| vec![cmdr(c), main(filler, 99)];
    assert_eq!(
        check(
            &conn,
            "paupercommander",
            &deck("Tatyova, Benthic Druid", "Forest")
        )
        .unwrap(),
        vec![]
    );
    assert_eq!(
        check(
            &conn,
            "paupercommander",
            &deck("Murmuring Mystic", "Island")
        )
        .unwrap(),
        vec![]
    );
    assert_eq!(
        check(&conn, "paupercommander", &deck("Online Hero", "Mountain")).unwrap(),
        vec![]
    );
    let issues = check(&conn, "paupercommander", &deck("Arena Hero", "Mountain")).unwrap();
    assert_eq!(kinds(&issues), [IssueKind::NotLegal]);
    let issues = check(
        &conn,
        "paupercommander",
        &deck("Krenko, Mob Boss", "Mountain"),
    )
    .unwrap();
    assert_eq!(kinds(&issues), [IssueKind::NotLegal]);
    assert_eq!(
        issues[0].message,
        "Krenko, Mob Boss is not legal in Pauper Commander."
    );
    // A common creature never printed at uncommon.
    let issues = check(&conn, "paupercommander", &deck("Goblin Guide", "Mountain")).unwrap();
    assert_eq!(kinds(&issues), [IssueKind::NotACommander]);
    assert_eq!(
        issues[0].message,
        "Goblin Guide was never printed at uncommon, so it can't be your commander in Pauper Commander."
    );
    // The uncommon is still not legal in the 99.
    let in_deck = vec![
        cmdr("Tatyova, Benthic Druid"),
        main("Murmuring Mystic", 1),
        main("Island", 98),
    ];
    let issues = check(&conn, "paupercommander", &in_deck).unwrap();
    assert_eq!(kinds(&issues), [IssueKind::NotLegal]);

    // Scryfall's old encoding: restricted = legal only as the commander.
    restrict(&conn, "Lightning Bolt", &["paupercommander"]);
    set(
        &conn,
        "Lightning Bolt",
        "type_line = 'Creature — Bolt', rarity = 'uncommon'",
    );
    assert_eq!(
        check(
            &conn,
            "paupercommander",
            &deck("Lightning Bolt", "Mountain")
        )
        .unwrap(),
        vec![]
    );
    let issues = check(
        &conn,
        "paupercommander",
        &[
            cmdr("Murmuring Mystic"),
            main("Lightning Bolt", 1),
            main("Island", 98),
        ],
    )
    .unwrap();
    // Bolt is red: outside the identity too.
    assert_eq!(
        kinds(&issues),
        [IssueKind::NotLegal, IssueKind::OutsideColorIdentity]
    );
    assert_eq!(
        issues[0].message,
        "Lightning Bolt is legal in Pauper Commander only as the commander."
    );
}

#[test]
fn oathbreaker() {
    let conn = catalog();
    add(
        &conn,
        "Chandra, Torch of Defiance",
        "Legendary Planeswalker — Chandra",
        "",
        R,
    );
    add(
        &conn,
        "Jace, the Mind Sculptor",
        "Legendary Planeswalker — Jace",
        "",
        U,
    );
    let ok = vec![
        cmdr("Chandra, Torch of Defiance"),
        cmdr("Lightning Bolt"),
        main("Mountain", 58),
    ];
    assert_eq!(check(&conn, "oathbreaker", &ok).unwrap(), vec![]);

    let issues = check(
        &conn,
        "oathbreaker",
        &[cmdr("Chandra, Torch of Defiance"), main("Mountain", 59)],
    )
    .unwrap();
    assert_eq!(kinds(&issues), [IssueKind::MissingCommander]);
    assert!(
        issues[0].message.contains("signature spell"),
        "{}",
        issues[0].message
    );

    let issues = check(
        &conn,
        "oathbreaker",
        &[cmdr("Lightning Bolt"), main("Mountain", 59)],
    )
    .unwrap();
    assert_eq!(kinds(&issues), [IssueKind::MissingCommander]);
    assert!(
        issues[0].message.contains("oathbreaker (a planeswalker"),
        "{}",
        issues[0].message
    );

    let deck = vec![
        cmdr("Chandra, Torch of Defiance"),
        cmdr("Jace, the Mind Sculptor"),
        cmdr("Counterspell"),
        cmdr("Lightning Bolt"),
        main("Mountain", 56),
    ];
    let issues = check(&conn, "oathbreaker", &deck).unwrap();
    assert_eq!(
        kinds(&issues),
        [IssueKind::InvalidCommanders, IssueKind::InvalidCommanders]
    );

    // Signature spell outside the oathbreaker's identity; a creature in the
    // commander board.
    let deck = vec![
        cmdr("Chandra, Torch of Defiance"),
        cmdr("Counterspell"),
        cmdr("Goblin Guide"),
        main("Mountain", 57),
    ];
    let issues = check(&conn, "oathbreaker", &deck).unwrap();
    assert_eq!(
        kinds(&issues),
        [IssueKind::OutsideColorIdentity, IssueKind::NotACommander]
    );
    assert_eq!(
        issues[0].message,
        "Counterspell (blue) is outside your oathbreaker's color identity (red)."
    );
    let issues = check(
        &conn,
        "oathbreaker",
        &[
            cmdr("Chandra, Torch of Defiance"),
            cmdr("Lightning Bolt"),
            main("Mountain", 57),
        ],
    )
    .unwrap();
    assert_eq!(
        issues[0].message,
        "The deck has 59 cards (oathbreaker and signature spell included); Oathbreaker decks need exactly 60."
    );
}

#[test]
fn tiny_leaders() {
    let conn = catalog();
    add(
        &conn,
        "Zada, Hedron Grinder",
        "Legendary Creature — Goblin Ally",
        "",
        R,
    );
    set(&conn, "Zada, Hedron Grinder", "cmc = 4");
    add(
        &conn,
        "Feldon of the Third Path",
        "Legendary Creature — Human Artificer",
        "",
        R,
    );
    set(&conn, "Feldon of the Third Path", "cmc = 3");
    add(&conn, "Fireball", "Sorcery", "", R);
    set(&conn, "Fireball", "cmc = 1");
    add(&conn, "Banefire", "Sorcery", "", R);
    set(&conn, "Banefire", "cmc = 3.5");
    let ok = vec![
        cmdr("Feldon of the Third Path"),
        main("Fireball", 1),
        main("Mountain", 48),
        side("Lightning Bolt", 1),
        side("Mountain", 9),
    ];
    assert_eq!(check(&conn, "tlr", &ok).unwrap(), vec![]);
    let bad = vec![
        cmdr("Zada, Hedron Grinder"),
        main("Banefire", 1),
        main("Mountain", 48),
        side("Mountain", 11),
    ];
    let issues = check(&conn, "tlr", &bad).unwrap();
    assert_eq!(
        kinds(&issues),
        [
            IssueKind::SideboardTooLarge { count: 11, max: 10 },
            IssueKind::ManaValueTooHigh { max: 3 },
            IssueKind::ManaValueTooHigh { max: 3 },
        ]
    );
    assert_eq!(
        issues[1].message,
        "Zada, Hedron Grinder has mana value 4; Tiny Leaders allows at most 3."
    );
    assert_eq!(
        issues[2].message,
        "Banefire has mana value 3.5; Tiny Leaders allows at most 3."
    );
}

#[test]
fn order_and_no_duplicates() {
    let conn = catalog();
    ban(&conn, "Sol Ring", &["commander"]);
    let deck = vec![
        main("Counterspell", 1),
        main("Sol Ring", 1),
        side("Counterspell", 1),
        cmdr("Krenko, Mob Boss"),
        main("Sol Ring", 1),
        main("Mountain", 50),
    ];
    let issues = check(&conn, "commander", &deck).unwrap();
    assert_eq!(
        kinds(&issues),
        [
            IssueKind::TooFewCards {
                count: 54,
                min: 100
            },
            IssueKind::SideboardTooLarge { count: 1, max: 0 },
            // Counterspell: once, though it's in two entries.
            IssueKind::OutsideColorIdentity,
            IssueKind::TooManyCopies { count: 2, max: 1 },
            IssueKind::Banned,
        ]
    );
    assert_eq!(issues[2].card_name.as_deref(), Some("Counterspell"));
    assert_eq!(issues[4].card_name.as_deref(), Some("Sol Ring"));
}

#[test]
fn reads_real_rows_shape() {
    // Keywords JSON and partner text without reminder text, as imported.
    let conn = catalog();
    add(
        &conn,
        "Kraum, Ludevic's Opus",
        "Legendary Creature — Zombie Horror",
        "Flying, haste\nPartner (You can have two commanders if both have partner.)",
        U | R,
    );
    set(
        &conn,
        "Kraum, Ludevic's Opus",
        "oracle_text_plain = 'Flying, haste\nPartner', keywords = '[\"Flying\",\"Haste\",\"Partner\"]'",
    );
    add(
        &conn,
        "Tymna the Weaver",
        "Legendary Creature — Human Cleric",
        "Lifelink\nPartner (You can have two commanders if both have partner.)",
        W | B,
    );
    set(
        &conn,
        "Tymna the Weaver",
        "oracle_text_plain = 'Lifelink\nPartner'",
    );
    assert_eq!(
        check(
            &conn,
            "commander",
            &pair_deck("Kraum, Ludevic's Opus", "Tymna the Weaver")
        )
        .unwrap(),
        vec![]
    );
}

// ---------------------------------------------------------------------------
// Real catalog

fn real_db() -> Option<Connection> {
    let path = std::env::var("SCROLLRACK_DB")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|_| {
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data/scrollrack.sqlite")
        });
    if !path.exists() {
        eprintln!("no database at {}", path.display());
        return None;
    }
    Some(db::open_read_only(&path).unwrap())
}

/// Entries from `(board, quantity, name)` using each card's default printing.
fn real_deck(conn: &Connection, list: &[(Board, u32, &str)]) -> Vec<Entry> {
    list.iter()
        .map(|&(board, quantity, name)| {
            let oracle_id: String = conn
                .query_row(
                    "SELECT coalesce(oracle_id, id) FROM cards WHERE name = ?1 AND is_default
                     ORDER BY released_at LIMIT 1",
                    [name],
                    |r| r.get(0),
                )
                .unwrap_or_else(|e| panic!("{name}: {e}"));
            let card_id = crate::search::default_printing(conn, &oracle_id)
                .unwrap()
                .unwrap();
            Entry {
                board,
                card_id,
                oracle_id,
                quantity,
            }
        })
        .collect()
}

fn timed_check(conn: &Connection, format: &str, deck: &[Entry]) -> Vec<Issue> {
    let mut times = Vec::new();
    let mut issues = Vec::new();
    for _ in 0..5 {
        let t = std::time::Instant::now();
        issues = check(conn, format, deck).unwrap();
        times.push(t.elapsed());
    }
    times.sort();
    eprintln!(
        "{format}: {} entries, median {:?}, min {:?}",
        deck.len(),
        times[2],
        times[0]
    );
    issues
}

/// `cargo test --release -p scrollrack-core --lib legality::tests::real_db -- --ignored --nocapture`
#[test]
#[ignore]
fn real_db_decks() {
    use Board::{Commander, Main, Sideboard};
    let Some(conn) = real_db() else { return };

    // Modern Burn.
    let burn = real_deck(
        &conn,
        &[
            (Main, 4, "Goblin Guide"),
            (Main, 4, "Monastery Swiftspear"),
            (Main, 4, "Eidolon of the Great Revel"),
            (Main, 4, "Lightning Bolt"),
            (Main, 4, "Lava Spike"),
            (Main, 4, "Rift Bolt"),
            (Main, 4, "Skewer the Critics"),
            (Main, 4, "Boros Charm"),
            (Main, 4, "Lightning Helix"),
            (Main, 4, "Searing Blaze"),
            (Main, 4, "Inspiring Vantage"),
            (Main, 4, "Sacred Foundry"),
            (Main, 4, "Arid Mesa"),
            (Main, 2, "Bloodstained Mire"),
            (Main, 6, "Mountain"),
            (Sideboard, 3, "Path to Exile"),
            (Sideboard, 3, "Smash to Smithereens"),
            (Sideboard, 3, "Deflecting Palm"),
            (Sideboard, 2, "Kor Firewalker"),
            (Sideboard, 4, "Rest in Peace"),
        ],
    );
    assert_eq!(timed_check(&conn, "modern", &burn), vec![]);

    // Mono-red Krenko, singleton.
    let mut krenko: Vec<(Board, u32, &str)> = vec![(Commander, 1, "Krenko, Mob Boss")];
    for name in [
        "Sol Ring",
        "Arcane Signet",
        "Mind Stone",
        "Fellwar Stone",
        "Thought Vessel",
        "Lightning Greaves",
        "Swiftfoot Boots",
        "Skullclamp",
        "Goblin Chieftain",
        "Goblin King",
        "Goblin Warchief",
        "Goblin Matron",
        "Goblin Recruiter",
        "Goblin Ringleader",
        "Goblin Lackey",
        "Goblin Instigator",
        "Goblin Rabblemaster",
        "Legion Loyalist",
        "Skirk Prospector",
        "Siege-Gang Commander",
        "Beetleback Chief",
        "Krenko, Tin Street Kingpin",
        "Purphoros, God of the Forge",
        "Impact Tremors",
        "Shared Animosity",
        "Coat of Arms",
        "Goblin Bombardment",
        "Lightning Bolt",
        "Chaos Warp",
        "Vandalblast",
        "Blasphemous Act",
        "Shock",
        "Faithless Looting",
        "Wheel of Fortune",
        "Reforge the Soul",
        "Mogg War Marshal",
        "Battle Hymn",
        "Brightstone Ritual",
        "Empty the Warrens",
        "Hellrider",
    ] {
        krenko.push((Main, 1, name));
    }
    let basics = 100 - u32::try_from(krenko.len()).unwrap();
    krenko.push((Main, basics, "Mountain"));
    let krenko = real_deck(&conn, &krenko);
    assert_eq!(timed_check(&conn, "commander", &krenko), vec![]);

    // A partner pair and a Background pair.
    for (a, b, filler) in [
        ("Thrasios, Triton Hero", "Tymna the Weaver", "Wastes"),
        ("Wilson, Refined Grizzly", "Raised by Giants", "Forest"),
        ("Clara Oswald", "The Tenth Doctor", "Mountain"),
        (
            "Pir, Imaginative Rascal",
            "Toothy, Imaginary Friend",
            "Island",
        ),
    ] {
        let deck = real_deck(
            &conn,
            &[(Commander, 1, a), (Commander, 1, b), (Main, 98, filler)],
        );
        assert_eq!(
            check(&conn, "commander", &deck).unwrap(),
            vec![],
            "{a} + {b}"
        );
    }

    // Known banned / restricted cards.
    let spot = |format: &str, name: &str| -> Vec<IssueKind> {
        let deck = real_deck(&conn, &[(Main, 1, name)]);
        kinds(&check(&conn, format, &deck).unwrap())
            .into_iter()
            .filter(|k| {
                !matches!(
                    k,
                    IssueKind::TooFewCards { .. } | IssueKind::MissingCommander
                )
            })
            .collect()
    };
    assert_eq!(spot("modern", "Oko, Thief of Crowns"), [IssueKind::Banned]);
    assert_eq!(spot("legacy", "Black Lotus"), [IssueKind::Banned]);
    assert_eq!(spot("commander", "Black Lotus"), [IssueKind::Banned]);
    assert_eq!(spot("pauper", "Gush"), [IssueKind::Banned]);
    assert_eq!(spot("modern", "Black Lotus"), [IssueKind::NotLegal]);
    assert_eq!(spot("vintage", "Black Lotus"), vec![]);
    let two_lotus = real_deck(&conn, &[(Main, 2, "Black Lotus")]);
    assert!(
        check(&conn, "vintage", &two_lotus)
            .unwrap()
            .iter()
            .any(|i| i.kind == IssueKind::Restricted { count: 2 })
    );
    // Duel Commander's "banned as commander" list.
    let edric = real_deck(
        &conn,
        &[
            (Commander, 1, "Edric, Spymaster of Trest"),
            (Main, 99, "Wastes"),
        ],
    );
    let issues = check(&conn, "duel", &edric).unwrap();
    assert_eq!(kinds(&issues), [IssueKind::NotACommander], "{issues:?}");
    // Pauper Commander: an uncommon legendary leads.
    let tatyova = real_deck(
        &conn,
        &[
            (Commander, 1, "Tatyova, Benthic Druid"),
            (Main, 99, "Forest"),
        ],
    );
    assert_eq!(check(&conn, "paupercommander", &tatyova).unwrap(), vec![]);
}
