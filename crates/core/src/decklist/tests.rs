use rusqlite::{Connection, params};

use super::*;
use crate::db;
use crate::model::text;

// ---------------------------------------------------------------- parse

/// `(board, quantity, name, set, number, finish)` of each entry.
type Row<'a> = (
    Board,
    u32,
    &'a str,
    Option<&'a str>,
    Option<&'a str>,
    Option<Finish>,
);

fn rows(list: &ParsedList) -> Vec<Row<'_>> {
    list.entries
        .iter()
        .map(|e| {
            (
                e.board,
                e.quantity,
                e.name.as_str(),
                e.set_code.as_deref(),
                e.collector_number.as_deref(),
                e.finish,
            )
        })
        .collect()
}

/// `(board, quantity, name)` of each entry.
fn cards(text: &str) -> Vec<(Board, u32, String)> {
    let list = parse(text);
    assert_eq!(list.errors, [], "{text}");
    list.entries
        .into_iter()
        .map(|e| (e.board, e.quantity, e.name))
        .collect()
}

fn c(board: Board, quantity: u32, name: &str) -> (Board, u32, String) {
    (board, quantity, name.to_string())
}

use Board::{Commander, Companion, Main, Maybe, Sideboard};

#[test]
fn arena_export() {
    let list = parse(
        "About\nName Mono-Red Aggro\n\nCommander\n1 Krenko, Mob Boss (DDT) 52\n\n\
         Companion\n1 Lurrus of the Dream-Den (IKO) 226\n\n\
         Deck\n4 Lightning Bolt (M10) 146\n4 Monastery Swiftspear\n\n\
         Sideboard\n2 Duress (M21) 96 *F*\n1 Fire // Ice (MH2) 290 *E*\n",
    );
    assert_eq!(list.name.as_deref(), Some("Mono-Red Aggro"));
    assert_eq!(list.errors, []);
    assert_eq!(
        rows(&list),
        [
            (
                Commander,
                1,
                "Krenko, Mob Boss",
                Some("ddt"),
                Some("52"),
                None
            ),
            (
                Companion,
                1,
                "Lurrus of the Dream-Den",
                Some("iko"),
                Some("226"),
                None
            ),
            (Main, 4, "Lightning Bolt", Some("m10"), Some("146"), None),
            (Main, 4, "Monastery Swiftspear", None, None, None),
            (
                Sideboard,
                2,
                "Duress",
                Some("m21"),
                Some("96"),
                Some(Finish::Foil)
            ),
            (
                Sideboard,
                1,
                "Fire // Ice",
                Some("mh2"),
                Some("290"),
                Some(Finish::Etched)
            ),
        ]
    );
    let lines: Vec<usize> = list.entries.iter().map(|e| e.line).collect();
    assert_eq!(lines, [5, 8, 11, 12, 15, 16]);
}

#[test]
fn mtgo_blank_line_starts_sideboard() {
    assert_eq!(
        cards("4 Lightning Bolt\n20 Mountain\n\n3 Smash to Smithereens\n1 Fire/Ice\n"),
        [
            c(Main, 4, "Lightning Bolt"),
            c(Main, 20, "Mountain"),
            c(Sideboard, 3, "Smash to Smithereens"),
            c(Sideboard, 1, "Fire/Ice"),
        ]
    );
    // Leading and repeated blank lines don't move anything.
    assert_eq!(
        cards("\n\n4 Opt\n\n\n2 Duress\n\n1 Negate"),
        [
            c(Main, 4, "Opt"),
            c(Sideboard, 2, "Duress"),
            c(Sideboard, 1, "Negate")
        ]
    );
}

#[test]
fn blank_lines_between_explicit_sections_dont_flip() {
    assert_eq!(
        cards("Deck\n4 Opt\n\n4 Island\n\nSideboard\n2 Negate\n\n1 Duress"),
        [
            c(Main, 4, "Opt"),
            c(Main, 4, "Island"),
            c(Sideboard, 2, "Negate"),
            c(Sideboard, 1, "Duress"),
        ]
    );
    // A blank line after the commander block returns to the deck.
    assert_eq!(
        cards("Commander\n1 Krenko, Mob Boss\n\n1 Sol Ring\n1 Mountain"),
        [
            c(Commander, 1, "Krenko, Mob Boss"),
            c(Main, 1, "Sol Ring"),
            c(Main, 1, "Mountain"),
        ]
    );
}

#[test]
fn header_variants() {
    let text = "MAINBOARD:\n4 Opt\nSideboard:\n1 Negate\nmain\n1 Island\n\
                SB\n1 Duress\nMaybeboard\n1 Shock\nConsidering:\n1 Cut\n\
                Deck (60)\n1 Bolt\nSideboard (15)\n1 Pyroblast\nMain Deck\n1 Forest\n\
                COMMANDERS\n1 Tymna\ncompanion:\n1 Jegantha";
    assert_eq!(
        cards(text),
        [
            c(Main, 4, "Opt"),
            c(Sideboard, 1, "Negate"),
            c(Main, 1, "Island"),
            c(Sideboard, 1, "Duress"),
            c(Maybe, 1, "Shock"),
            c(Maybe, 1, "Cut"),
            c(Main, 1, "Bolt"),
            c(Sideboard, 1, "Pyroblast"),
            c(Main, 1, "Forest"),
            c(Commander, 1, "Tymna"),
            c(Companion, 1, "Jegantha"),
        ]
    );
}

#[test]
fn comment_headers_and_comments() {
    // Moxfield-style `// Sideboard`, plus ordinary comments.
    let text = "// Burn by someone\n# tuned for FNM\n4 Lightning Bolt\n// Creatures\n\
                4 Goblin Guide\n\n// Sideboard\n2 Smash to Smithereens\n#Maybeboard\n1 Shock";
    assert_eq!(
        cards(text),
        [
            c(Main, 4, "Lightning Bolt"),
            c(Main, 4, "Goblin Guide"),
            c(Sideboard, 2, "Smash to Smithereens"),
            c(Maybe, 1, "Shock"),
        ]
    );
}

#[test]
fn category_headers() {
    let text = "Creatures (4)\n4 Goblin Guide\nLands (20)\n20 Mountain\n\n\
                Sideboard (2)\n2 Duress";
    assert_eq!(
        cards(text),
        [
            c(Main, 4, "Goblin Guide"),
            c(Main, 20, "Mountain"),
            c(Sideboard, 2, "Duress"),
        ]
    );
}

#[test]
fn line_prefixes_and_quantities() {
    let text = "4x Lightning Bolt\n4X Opt\n2 x Shock\nSB: 2 Duress\nsb:1x Negate\n\
                Sideboard: 1 Pyroblast\nCommander: 1 Krenko, Mob Boss\nIsland\n\
                Circle of Protection: Red\n1 Circle of Protection: Blue";
    assert_eq!(
        cards(text),
        [
            c(Main, 4, "Lightning Bolt"),
            c(Main, 4, "Opt"),
            c(Main, 2, "Shock"),
            c(Sideboard, 2, "Duress"),
            c(Sideboard, 1, "Negate"),
            c(Sideboard, 1, "Pyroblast"),
            c(Commander, 1, "Krenko, Mob Boss"),
            c(Main, 1, "Island"),
            c(Main, 1, "Circle of Protection: Red"),
            c(Main, 1, "Circle of Protection: Blue"),
        ]
    );
}

#[test]
fn printings_and_markers() {
    let list = parse(
        "1 Sol Ring (C21) 263 *F*\n1 Opt (XLN)\n1 Delver of Secrets (plst) ISD-51\n\
         1 Bolt (2XM) 117★ *e*\n1 B.F.M. (Big Furry Monster)\n\
         1 B.F.M. (Big Furry Monster) (UGL) 28\n1 Erase (Not the Urza's Legacy One)\n\
         1x Atraxa, Praetors' Voice (2x2) 190 [Commander{top}]\n\
         1x Sol Ring (c21) 263 [Ramp] ^Have,#37d67a^\n1x Cut (mh3) 1 [Maybeboard{noDeck}]\n\
         1 Kenrith *CMDR*\n1 Shock *F* (M21) 159\n1 Lightning Bolt [M10]\n1 Opt (XLN) 65 *X*",
    );
    assert_eq!(list.errors, []);
    assert_eq!(
        rows(&list),
        [
            (
                Main,
                1,
                "Sol Ring",
                Some("c21"),
                Some("263"),
                Some(Finish::Foil)
            ),
            (Main, 1, "Opt", Some("xln"), None, None),
            (
                Main,
                1,
                "Delver of Secrets",
                Some("plst"),
                Some("ISD-51"),
                None
            ),
            (
                Main,
                1,
                "Bolt",
                Some("2xm"),
                Some("117★"),
                Some(Finish::Etched)
            ),
            (Main, 1, "B.F.M. (Big Furry Monster)", None, None, None),
            (
                Main,
                1,
                "B.F.M. (Big Furry Monster)",
                Some("ugl"),
                Some("28"),
                None
            ),
            (
                Main,
                1,
                "Erase (Not the Urza's Legacy One)",
                None,
                None,
                None
            ),
            (
                Commander,
                1,
                "Atraxa, Praetors' Voice",
                Some("2x2"),
                Some("190"),
                None
            ),
            (Main, 1, "Sol Ring", Some("c21"), Some("263"), None),
            (Maybe, 1, "Cut", Some("mh3"), Some("1"), None),
            (Commander, 1, "Kenrith", None, None, None),
            (
                Main,
                1,
                "Shock",
                Some("m21"),
                Some("159"),
                Some(Finish::Foil)
            ),
            (Main, 1, "Lightning Bolt", None, None, None),
            (Main, 1, "Opt", Some("xln"), Some("65"), None),
        ]
    );
}

/// The board and categories of each card of a list.
fn categorized(text: &str) -> Vec<(Board, Vec<String>)> {
    let list = parse(text);
    assert_eq!(list.errors, [], "{text}");
    (list.entries.into_iter())
        .map(|e| (e.board, e.categories))
        .collect()
}

#[test]
fn categories_come_after_the_card() {
    for (line, board, categories) in [
        ("1x Sol Ring (c21) 263 [Ramp]", Main, &["Ramp"][..]),
        (
            "1x Sol Ring [Ramp{top},Card  draw]",
            Main,
            &["Ramp", "Card draw"],
        ),
        ("1x Duress [Sideboard,Discard]", Sideboard, &["Discard"]),
        ("1 Krenko [Commander{top}]", Commander, &[]),
        ("1x Opt (xln) 65 *F* [Draw] ^Have,#37d67a^", Main, &["Draw"]),
        (
            "1 Opt (XLN) 65 *F* #Card draw #!Cheap",
            Main,
            &["Cheap", "Card draw"],
        ),
        ("1 Opt #Draw", Main, &["Draw"]),
        // Not ones: a set, a comment, and a board that isn't the card's.
        ("1 Opt [XLN]", Main, &[]),
        ("1 Opt (XLN) 65 [XLN]", Main, &["XLN"]),
        ("1 Opt # the good one", Main, &[]),
        ("1 Opt [Draw,Maybeboard]", Main, &["Draw"]),
    ] {
        let list = parse(line);
        assert_eq!(list.errors, [], "{line}");
        let [entry] = &list.entries[..] else {
            panic!("{line}: {list:?}");
        };
        assert!(!entry.name.contains(['[', '#']), "{line}: {}", entry.name);
        assert_eq!(entry.board, board, "{line}");
        assert_eq!(entry.categories, categories, "{line}");
    }
    // A heading says what's under it, which the cards say better.
    assert_eq!(categorized("Creatures (1)\n1 Shock"), [(Main, vec![])]);
}

#[test]
fn whitespace_crlf_and_bom() {
    let list = parse(
        "\u{feff}About\r\nName  My Deck \r\n\r\nDeck\r\n  4   Lightning Bolt  \r\n\t2 Opt\t\r\n",
    );
    assert_eq!(list.name.as_deref(), Some("My Deck"));
    assert_eq!(
        rows(&list),
        [
            (Main, 4, "Lightning Bolt", None, None, None),
            (Main, 2, "Opt", None, None, None),
        ]
    );
}

#[test]
fn about_without_deck_header() {
    let list = parse("About\nName Burn\n4 Lightning Bolt\n\n2 Duress");
    assert_eq!(list.name.as_deref(), Some("Burn"));
    assert_eq!(
        rows(&list),
        [
            (Main, 4, "Lightning Bolt", None, None, None),
            (Sideboard, 2, "Duress", None, None, None),
        ]
    );
}

#[test]
fn bad_lines_are_errors() {
    let list =
        parse("4 Opt\n0 Island\n10000 Forest\n99999999999999999999 Swamp\n4x\n4 *F*\n2 Shock");
    assert_eq!(
        rows(&list),
        [
            (Main, 4, "Opt", None, None, None),
            (Main, 2, "Shock", None, None, None),
        ]
    );
    let errs: Vec<(usize, &str)> = list
        .errors
        .iter()
        .map(|e| (e.line, e.text.as_str()))
        .collect();
    assert_eq!(
        errs,
        [
            (2, "0 Island"),
            (3, "10000 Forest"),
            (4, "99999999999999999999 Swamp"),
            (5, "4x"),
            (6, "4 *F*"),
        ]
    );
    assert!(list.errors[0].message.contains("at least 1"));
    assert!(list.errors[1].message.contains("too large"));
    assert!(list.errors[3].message.contains("name"));
    // The maximum itself is fine.
    assert_eq!(
        cards("9999 Relentless Rats"),
        [c(Main, 9999, "Relentless Rats")]
    );
}

#[test]
fn empty_input() {
    assert_eq!(parse(""), ParsedList::default());
    assert_eq!(parse("\n \r\n// nothing\n"), ParsedList::default());
}

#[test]
fn never_panics() {
    // Deterministic xorshift over characters that matter to the parser.
    const ALPHABET: &[char] = &[
        '1', '0', '9', 'x', 'X', ' ', '\t', '\n', '\r', '(', ')', '[', ']', '{', '}', '*', '^',
        '/', '#', ':', 'F', 'E', 'S', 'B', 'a', 'é', '★', '’', '\u{feff}', 'D', 'e', 'c', 'k',
    ];
    let mut seed: u64 = 0x2545_f491_4f6c_dd1d;
    let mut next = move || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    for _ in 0..3000 {
        let len = (next() % 40) as usize;
        let s: String = (0..len)
            .map(|_| ALPHABET[(next() % ALPHABET.len() as u64) as usize])
            .collect();
        let list = parse(&s);
        for e in &list.entries {
            assert!(e.quantity >= 1 && e.quantity <= MAX_QUANTITY, "{s:?}");
            assert!(!e.name.is_empty(), "{s:?}");
        }
    }
    for s in [
        "(", ")", "()", "1 ()", "1 (a)", "*", "**", "1 **", "[", "^", "SB:", ":", "1 x", "x",
    ] {
        parse(s);
    }
}

// ------------------------------------------------------------- catalog

/// A minimal printing: `name` may be `A // B` (faces are added).
fn add(conn: &Connection, id: &str, oracle: &str, name: &str, layout: &str, set: &str, cn: &str) {
    conn.execute(
        "INSERT INTO cards (id, oracle_id, name, name_folded, lang, layout, type_line, set_code,
                            set_name, collector_number, rarity, released_at, legal_formats,
                            finishes)
         VALUES (?1, ?2, ?3, ?4, 'en', ?5, 'Instant', ?6, ?6, ?7, 'common', '2020-01-01', 1,
                 '[\"nonfoil\"]')",
        params![id, oracle, name, text::fold(name), layout, set, cn],
    )
    .unwrap();
    if name.contains(" // ") {
        for (i, face) in name.split(" // ").enumerate() {
            conn.execute(
                "INSERT INTO card_faces (card_id, face_index, name, name_folded)
                 VALUES (?1, ?2, ?3, ?4)",
                params![id, i, face, text::fold(face)],
            )
            .unwrap();
        }
    }
}

fn set(conn: &Connection, id: &str, assignments: &str) {
    conn.execute(
        &format!("UPDATE cards SET {assignments} WHERE id = ?1"),
        [id],
    )
    .unwrap();
}

fn catalog() -> Connection {
    let conn = db::open_in_memory().unwrap();
    add(
        &conn,
        "bolt-m10",
        "o-bolt",
        "Lightning Bolt",
        "normal",
        "m10",
        "146",
    );
    add(
        &conn,
        "bolt-2xm",
        "o-bolt",
        "Lightning Bolt",
        "normal",
        "2xm",
        "117",
    );
    add(
        &conn,
        "bolt-2xm-s",
        "o-bolt",
        "Lightning Bolt",
        "normal",
        "2xm",
        "117s",
    );
    set(&conn, "bolt-2xm-s", "promo = 1");
    add(
        &conn,
        "bolt-2xm-b",
        "o-bolt",
        "Lightning Bolt",
        "normal",
        "2xm",
        "380",
    );
    add(
        &conn,
        "bolt-art",
        "o-bolt-art",
        "Lightning Bolt // Lightning Bolt",
        "art_series",
        "a2xm",
        "5",
    );
    add(
        &conn,
        "fireice",
        "o-fireice",
        "Fire // Ice",
        "split",
        "mh2",
        "290",
    );
    add(
        &conn,
        "delver",
        "o-delver",
        "Delver of Secrets // Insectile Aberration",
        "transform",
        "isd",
        "51",
    );
    add(
        &conn,
        "giant",
        "o-giant",
        "Bonecrusher Giant // Stomp",
        "adventure",
        "eld",
        "115",
    );
    add(
        &conn,
        "bushi",
        "o-bushi",
        "Bushi Tenderfoot // Kenzo the Hardhearted",
        "flip",
        "chk",
        "2",
    );
    add(
        &conn,
        "valki",
        "o-valki",
        "Valki, God of Lies // Tibalt, Cosmic Impostor",
        "modal_dfc",
        "khm",
        "114",
    );
    add(
        &conn,
        "cut",
        "o-cut",
        "Cut // Ribbons",
        "aftermath",
        "akh",
        "223",
    );
    add(
        &conn,
        "lavaaxe",
        "o-lavaaxe",
        "Lava Axe",
        "normal",
        "m19",
        "150",
    );
    add(
        &conn,
        "lava-axe-pt",
        "o-lava-axe-pt",
        "Lava, Axe",
        "normal",
        "unk",
        "20230725",
    );
    set(
        &conn,
        "lava-axe-pt",
        "legal_formats = 0, promo_types = '[\"playtest\"]'",
    );
    add(
        &conn,
        "goblin-token",
        "o-goblin-token",
        "Goblin",
        "token",
        "tm10",
        "1",
    );
    set(
        &conn,
        "goblin-token",
        "type_line = 'Token Creature — Goblin'",
    );
    add(
        &conn,
        "treasure",
        "o-treasure",
        "Treasure",
        "token",
        "tclb",
        "2",
    );
    set(&conn, "treasure", "type_line = 'Token Artifact — Treasure'");
    add(
        &conn,
        "dom-card",
        "o-dom",
        "Llanowar Elves",
        "normal",
        "dom",
        "168",
    );
    add(
        &conn,
        "m19-elves",
        "o-dom",
        "Llanowar Elves",
        "normal",
        "m19",
        "314",
    );
    add(
        &conn,
        "ge-a",
        "o-ge-a",
        "Garbage Elemental",
        "normal",
        "ust",
        "82a",
    );
    add(
        &conn,
        "ge-c",
        "o-ge-c",
        "Garbage Elemental",
        "normal",
        "ust",
        "82c",
    );
    add(
        &conn,
        "underscores",
        "o-underscores",
        "_____",
        "normal",
        "unh",
        "23",
    );
    add(
        &conn,
        "aether",
        "o-aether",
        "Æther Vial",
        "normal",
        "dst",
        "91",
    );
    conn
}

fn resolve_text(conn: &Connection, text: &str) -> Resolved {
    resolve(conn, &parse(text)).unwrap()
}

/// `(card_id, name, printing_matched)` of each resolved entry.
fn picks(r: &Resolved) -> Vec<(&str, &str, bool)> {
    r.entries
        .iter()
        .map(|e| (e.card_id.as_str(), e.name.as_str(), e.printing_matched))
        .collect()
}

#[test]
fn resolves_names_and_printings() {
    let conn = catalog();
    let r = resolve_text(
        &conn,
        "4 Lightning Bolt (2XM) 117\n4 lightning bolt (M10)\n4 LIGHTNING-BOLT (2xm)\n\
         1 Lightning Bolt (2XM) 999\n1 Lightning Bolt (ZZZ) 1\n1 Lightning Bolt (ZZZ)\n\
         1 Æther Vial\n1 Aether Vial",
    );
    assert_eq!(r.unresolved, []);
    assert_eq!(
        picks(&r),
        [
            ("bolt-2xm", "Lightning Bolt", true),
            ("bolt-m10", "Lightning Bolt", true),
            // The set's regular printing: not the promo, not the borderless.
            ("bolt-2xm", "Lightning Bolt", true),
            // Unknown number: the set's printing, flagged inexact.
            ("bolt-2xm", "Lightning Bolt", false),
            // Unknown set: the default printing (newest regular), inexact.
            (default_bolt(&conn).as_str(), "Lightning Bolt", false),
            (default_bolt(&conn).as_str(), "Lightning Bolt", false),
            ("aether", "Æther Vial", true),
            ("aether", "Æther Vial", true),
        ]
    );
    assert!(
        r.entries
            .iter()
            .all(|e| e.oracle_id == "o-bolt" || e.oracle_id == "o-aether")
    );
    // Resolved entries keep their parsed line.
    assert_eq!(r.entries[1].entry.quantity, 4);
    assert_eq!(r.entries[1].entry.line, 2);
}

fn default_bolt(conn: &Connection) -> String {
    crate::search::default_printing(conn, "o-bolt")
        .unwrap()
        .unwrap()
}

#[test]
fn no_printing_uses_default() {
    let conn = catalog();
    let r = resolve_text(&conn, "4 Lightning Bolt");
    assert_eq!(
        picks(&r),
        [(default_bolt(&conn).as_str(), "Lightning Bolt", true)]
    );
}

#[test]
fn multi_part_names() {
    let conn = catalog();
    let r = resolve_text(
        &conn,
        "1 Fire // Ice\n1 Fire/Ice\n1 fire / ice\n1 Fire\n\
         1 Delver of Secrets\n1 Delver of Secrets // Insectile Aberration\n\
         1 Bonecrusher Giant\n1 Bushi Tenderfoot\n1 Valki, God of Lies\n1 Cut // Ribbons\n1 Cut/Ribbons",
    );
    assert_eq!(r.unresolved, []);
    let ids: Vec<&str> = r.entries.iter().map(|e| e.card_id.as_str()).collect();
    assert_eq!(
        ids,
        [
            "fireice", "fireice", "fireice", "fireice", "delver", "delver", "giant", "bushi",
            "valki", "cut", "cut"
        ]
    );
    assert_eq!(
        r.entries[4].name,
        "Delver of Secrets // Insectile Aberration"
    );
    // Back faces aren't names a list uses.
    let r = resolve_text(&conn, "1 Insectile Aberration\n1 Stomp");
    assert_eq!(r.entries, []);
    assert_eq!(r.unresolved.len(), 2);
}

#[test]
fn real_cards_beat_extras() {
    let conn = catalog();
    // The art series card's front face is also "Lightning Bolt".
    let r = resolve_text(&conn, "1 Lightning Bolt (A2XM) 5\n1 Goblin\n1 Treasure");
    assert_eq!(r.entries[0].card_id, "bolt-2xm", "art series never wins");
    assert!(!r.entries[0].printing_matched);
    // Only tokens are named that: they're what matches.
    assert_eq!(r.entries[1].card_id, "goblin-token");
    assert_eq!(r.entries[2].card_id, "treasure");
}

#[test]
fn same_folded_name() {
    let conn = catalog();
    let r = resolve_text(&conn, "1 Lava Axe\n1 Lava, Axe\n1 LAVA AXE");
    let ids: Vec<&str> = r.entries.iter().map(|e| e.card_id.as_str()).collect();
    assert_eq!(ids, ["lavaaxe", "lava-axe-pt", "lavaaxe"]);
    // A printing picks between same-named cards.
    let r = resolve_text(
        &conn,
        "1 Garbage Elemental (UST) 82c\n1 Garbage Elemental (UST) 82A",
    );
    let ids: Vec<&str> = r.entries.iter().map(|e| e.card_id.as_str()).collect();
    assert_eq!(ids, ["ge-c", "ge-a"]);
}

#[test]
fn arena_set_codes_and_alchemy_names() {
    let conn = catalog();
    let r = resolve_text(
        &conn,
        "4 Llanowar Elves (DAR) 168\n1 A-Lightning Bolt (Y22) 12\n1 _____",
    );
    assert_eq!(r.unresolved, []);
    assert_eq!(r.entries[0].card_id, "dom-card");
    assert!(r.entries[0].printing_matched);
    assert_eq!(r.entries[1].oracle_id, "o-bolt");
    assert!(!r.entries[1].printing_matched);
    assert_eq!(r.entries[2].card_id, "underscores");
}

#[test]
fn unknown_names_are_unresolved() {
    let conn = catalog();
    let r = resolve_text(&conn, "4 Lightning Bolt\n2 Not A Card\n1 A-\n1 Lightning");
    assert_eq!(r.entries.len(), 1);
    let names: Vec<&str> = r.unresolved.iter().map(|e| e.name.as_str()).collect();
    assert_eq!(names, ["Not A Card", "A-", "Lightning"]);
}

#[test]
fn resolves_on_user_connection() {
    // Same SQL on a user database (catalog tables unqualified).
    let conn = db::open_user_in_memory().unwrap();
    add(&conn, "opt", "o-opt", "Opt", "normal", "xln", "65");
    let r = resolve_text(&conn, "4 Opt (XLN) 65");
    assert_eq!(picks(&r), [("opt", "Opt", true)]);
}

// --------------------------------------------------------------- export

fn entry(board: Board, card_id: &str, oracle_id: &str, quantity: u32) -> ExportEntry {
    ExportEntry {
        board,
        card_id: card_id.into(),
        oracle_id: oracle_id.into(),
        quantity,
        ..ExportEntry::default()
    }
}

fn deck() -> Vec<ExportEntry> {
    vec![
        entry(Main, "bolt-m10", "o-bolt", 4),
        entry(Main, "delver", "o-delver", 4),
        ExportEntry {
            finish: Some(Finish::Foil),
            ..entry(Main, "fireice", "o-fireice", 2)
        },
        entry(Main, "giant", "o-giant", 3),
        entry(Commander, "valki", "o-valki", 1),
        entry(Companion, "bushi", "o-bushi", 1),
        ExportEntry {
            finish: Some(Finish::Etched),
            ..entry(Sideboard, "cut", "o-cut", 2)
        },
        ExportEntry {
            finish: Some(Finish::Nonfoil),
            ..entry(Sideboard, "dom-card", "o-dom", 1)
        },
        entry(Maybe, "lavaaxe", "o-lavaaxe", 1),
    ]
}

#[test]
fn arena_export_format() {
    let conn = catalog();
    let out = export(&conn, Some("Test\nDeck"), &deck(), Style::Arena).unwrap();
    assert_eq!(out.missing, Vec::<String>::new());
    assert_eq!(
        out.text,
        "About\nName Test Deck\n\n\
         Commander\n1 Valki, God of Lies (KHM) 114\n\n\
         Companion\n1 Bushi Tenderfoot (CHK) 2\n\n\
         Deck\n4 Lightning Bolt (M10) 146\n4 Delver of Secrets (ISD) 51\n\
         2 Fire // Ice (MH2) 290 *F*\n3 Bonecrusher Giant (ELD) 115\n\n\
         Sideboard\n2 Cut // Ribbons (AKH) 223 *E*\n1 Llanowar Elves (DAR) 168\n\n\
         Maybeboard\n1 Lava Axe (M19) 150\n"
    );
    // No name, empty sections left out.
    let out = export(
        &conn,
        None,
        &[entry(Main, "bolt-m10", "o-bolt", 4)],
        Style::Arena,
    )
    .unwrap();
    assert_eq!(out.text, "Deck\n4 Lightning Bolt (M10) 146\n");
    let out = export(&conn, Some("  "), &[], Style::Arena).unwrap();
    assert_eq!(out.text, "");
}

#[test]
fn deck_sites_get_the_categories() {
    let conn = catalog();
    let mut cards = deck();
    cards.truncate(2);
    let ramp = |c: &str| vec!["Board wipes".to_string(), c.to_string()];
    cards[0].categories = ramp("Ramp");
    cards[0].finish = Some(Finish::Foil);
    for (board, categories) in [
        (Sideboard, ramp("Ramp")),
        // That name would move it to the sideboard.
        (Main, ramp("Sideboard")),
        (Maybe, vec![]),
    ] {
        cards.push(ExportEntry {
            board,
            categories,
            ..entry(board, "dom-card", "o-dom", 1)
        });
    }
    let text = |style| export(&conn, Some("Deck"), &cards, style).unwrap().text;
    for style in [Style::Archidekt, Style::Moxfield, Style::Csv] {
        let text = text(style);
        let list = parse(&text);
        assert_eq!(list.errors, [], "{text}");
        let mut got = categorized(&text);
        let mut wanted: Vec<(Board, Vec<String>)> = (cards.iter())
            .map(|c| (c.board, c.categories.clone()))
            .collect();
        wanted[3].1.pop();
        got.iter_mut().for_each(|(_, names)| names.sort());
        got.sort();
        wanted.sort();
        assert_eq!(got, wanted, "{text}");
        let foil = |e: &&ParsedEntry| e.finish == Some(Finish::Foil);
        assert_eq!(list.entries.iter().filter(foil).count(), 1, "{text}");
    }
    for style in [Style::Arena, Style::Mtgo] {
        assert!(!text(style).contains("wipes"));
    }
    // Scryfall's set codes, not Arena's.
    let archidekt = text(Style::Archidekt);
    assert!(
        archidekt.contains("(dom) 168 [Sideboard,Board wipes,Ramp]\n"),
        "{archidekt}"
    );
    let moxfield = text(Style::Moxfield);
    assert!(
        moxfield.contains("(DOM) 168 #Board wipes #Ramp\n"),
        "{moxfield}"
    );
}

#[test]
fn mtgo_export_format() {
    let conn = catalog();
    // Commander and companion lead the sideboard whatever the input order.
    let mut entries = deck();
    entries.rotate_left(6);
    let out = export(&conn, Some("ignored"), &entries, Style::Mtgo).unwrap();
    assert_eq!(
        out.text,
        "4 Lightning Bolt\n4 Delver of Secrets\n2 Fire/Ice\n3 Bonecrusher Giant\n\n\
         1 Valki, God of Lies\n1 Bushi Tenderfoot\n2 Cut/Ribbons\n1 Llanowar Elves\n"
    );
    // Two printings of one card are one MTGO line.
    let out = export(
        &conn,
        None,
        &[
            entry(Main, "bolt-m10", "o-bolt", 2),
            entry(Main, "bolt-2xm", "o-bolt", 2),
        ],
        Style::Mtgo,
    )
    .unwrap();
    assert_eq!(out.text, "4 Lightning Bolt\n");
}

#[test]
fn export_falls_back_to_default_printing() {
    let conn = catalog();
    let entries = [
        entry(Main, "gone", "o-bolt", 4),
        entry(Main, "gone-too", "o-nothing", 1),
        entry(Sideboard, "gone-too", "o-nothing", 1),
        entry(Main, "opt", "o-opt", 0),
    ];
    let out = export(&conn, None, &entries, Style::Arena).unwrap();
    let default = default_bolt(&conn);
    let (set, cn): (String, String) = conn
        .query_row(
            "SELECT set_code, collector_number FROM cards WHERE id = ?1",
            [&default],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(
        out.text,
        format!("Deck\n4 Lightning Bolt ({}) {cn}\n", set.to_uppercase())
    );
    assert_eq!(out.missing, ["gone-too"]);
}

#[test]
fn round_trips() {
    let conn = catalog();
    let entries = deck();
    for style in [Style::Arena, Style::Mtgo] {
        let out = export(&conn, Some("Round Trip"), &entries, style).unwrap();
        let parsed = parse(&out.text);
        assert_eq!(parsed.errors, [], "{style:?}");
        let r = resolve(&conn, &parsed).unwrap();
        assert_eq!(r.unresolved, [], "{style:?}");
        // Export writes boards in the format's order; compare per board.
        let mut got: Vec<(Board, &str, u32, Option<Finish>)> = r
            .entries
            .iter()
            .map(|e| {
                (
                    e.entry.board,
                    e.oracle_id.as_str(),
                    e.entry.quantity,
                    e.entry.finish,
                )
            })
            .collect();
        let mut want: Vec<(Board, &str, u32, Option<Finish>)> = entries
            .iter()
            .filter(|e| style == Style::Arena || e.board != Maybe)
            .map(|e| {
                let board = match (style, e.board) {
                    (Style::Mtgo, Commander | Companion) => Sideboard,
                    (_, b) => b,
                };
                let finish = match (style, e.finish) {
                    (Style::Arena, Some(Finish::Foil | Finish::Etched)) => e.finish,
                    _ => None,
                };
                (board, e.oracle_id.as_str(), e.quantity, finish)
            })
            .collect();
        got.sort_by_key(|g| g.0);
        want.sort_by_key(|w| w.0);
        assert_eq!(got, want, "{style:?}\n{}", out.text);
        if style == Style::Arena {
            assert_eq!(parsed.name.as_deref(), Some("Round Trip"));
            // Arena keeps the exact printing.
            let mut ids: Vec<&str> = r.entries.iter().map(|e| e.card_id.as_str()).collect();
            let mut want: Vec<&str> = entries.iter().map(|e| e.card_id.as_str()).collect();
            ids.sort();
            want.sort();
            assert_eq!(ids, want);
            assert!(r.entries.iter().all(|e| e.printing_matched));
        }
    }
}

// ------------------------------------------------------- real catalog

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

const REAL_ARENA_60: &str = "About
Name Izzet Phoenix

Deck
4 Arclight Phoenix (GRN) 91
4 Ledger Shredder (SNC) 46
4 Consider (MID) 44
4 Opt (ELD) 59
4 Lightning Axe (SIR) 166
4 Fiery Impulse
3 Temporal Trespass (FRF) 55
4 Sleight of Hand (WOE) 67
2 Treasure Cruise (KTK) 59
4 Spirebluff Canal (OTJ) 270
4 Steam Vents (GRN) 257
2 Fable of the Mirror-Breaker (NEO) 141
4 Delver of Secrets (MID) 47
3 Bonecrusher Giant (ELD) 115
5 Island (UNF) 236
4 Mountain (ANB) 114
1 Fire // Ice (MH2) 290

Sideboard
2 Abrade (HOU) 83
2 Negate (DMU) 58
1 Shock (M21) 999
3 Aether Gust (M20) 42
2 Llanowar Elves (DAR) 168
1 Valki, God of Lies (KHM) 114
1 A-Lightning Axe (Y22) 9
2 Brazen Borrower (ELD) 39
2 Cut // Ribbons (AKH) 223
";

const REAL_COMMANDER: &str = "Commander
1 Krenko, Mob Boss (DDT) 52

Deck
1 Sol Ring (C21) 263
1 Arcane Signet (ELD) 331 *F*
1 Goblin Matron
1 Goblin Recruiter
1 Skirk Prospector
1 Goblin Chieftain
1 Goblin King
1 Goblin Warchief
1 Siege-Gang Commander
1 Beetleback Chief
1 Legion Loyalist
1 Goblin Bombardment
1 Impact Tremors
1 Purphoros, God of the Forge
1 Shared Animosity
1 Coat of Arms
1 Lightning Greaves
1 Swiftfoot Boots
1 Chaos Warp
1 Blasphemous Act
1 Mogg War Marshal
1 Boggart Shenanigans
1 Pashalik Mons
1 Hellrider
1 Conspicuous Snoop
1 Muxus, Goblin Grandee
1 Kiki-Jiki, Mirror Breaker
1 Zurgo and Ojutai
1 Valakut Exploration
1 Treasure Cruise
1 Jeska's Will
1 Ancient Copper Dragon
1 Brass's Bounty
1 Bonecrusher Giant
1 Esika's Chariot
1 Sundering Eruption
1 Hit the Mother Lode
31 Mountain
";

const REAL_MTGO: &str = "4 Ragavan, Nimble Pilferer
4 Dragon's Rage Channeler
4 Murktide Regent
4 Lightning Bolt
4 Expressive Iteration
4 Counterspell
4 Consider
2 Unholy Heat
4 Mishra's Bauble
4 Scalding Tarn
4 Spirebluff Canal
4 Steam Vents
4 Fiery Islet
1 Island
1 Mountain
4 Brazen Borrower
2 Fire/Ice

2 Engineered Explosives
2 Blood Moon
3 Mystical Dispute
2 Force of Negation
2 Fury
1 Kozilek's Return
1 Wear/Tear
1 Delver of Secrets/Insectile Aberration
1 Jace, Vryn's Prodigy
";

/// Realistic lists against the real catalog, with timings.
/// `cargo test --release -p scrollrack-core --lib decklist::tests::real_db -- --ignored --nocapture`.
#[test]
#[ignore]
fn real_db_lists() {
    let Some(conn) = real_db() else { return };
    for (label, text) in [
        ("arena 60", REAL_ARENA_60),
        ("commander", REAL_COMMANDER),
        ("mtgo", REAL_MTGO),
    ] {
        let list = parse(text);
        assert_eq!(list.errors, [], "{label}");
        let start = std::time::Instant::now();
        let r = resolve(&conn, &list).unwrap();
        let took = start.elapsed();
        let inexact: Vec<String> = r
            .entries
            .iter()
            .filter(|e| !e.printing_matched)
            .map(|e| {
                format!(
                    "{} ({:?} {:?})",
                    e.name, e.entry.set_code, e.entry.collector_number
                )
            })
            .collect();
        eprintln!(
            "{label}: {} lines in {took:?}, inexact: {inexact:?}",
            list.entries.len()
        );
        assert_eq!(r.unresolved, [], "{label}");
        if label == "arena 60" {
            // A number not in the set, and an Alchemy card under Arena's
            // `Y22` code (resolved to the paper card).
            assert_eq!(inexact.len(), 2, "{inexact:?}");
        } else {
            assert_eq!(inexact, Vec::<String>::new());
        }

        let entries: Vec<ExportEntry> = r
            .entries
            .iter()
            .map(|e| ExportEntry {
                board: e.entry.board,
                card_id: e.card_id.clone(),
                oracle_id: e.oracle_id.clone(),
                quantity: e.entry.quantity,
                finish: e.entry.finish,
                ..ExportEntry::default()
            })
            .collect();
        for style in [Style::Arena, Style::Mtgo] {
            let start = std::time::Instant::now();
            let out = export(&conn, list.name.as_deref(), &entries, style).unwrap();
            let took = start.elapsed();
            assert_eq!(out.missing, Vec::<String>::new());
            let again = resolve(&conn, &parse(&out.text)).unwrap();
            assert_eq!(again.unresolved, [], "{label} {style:?}\n{}", out.text);
            let oracles = |r: &Resolved| {
                let mut v: Vec<(String, u32)> = r
                    .entries
                    .iter()
                    .map(|e| (e.oracle_id.clone(), e.entry.quantity))
                    .collect();
                v.sort();
                v
            };
            if style == Style::Arena {
                let ids = |r: &Resolved| {
                    r.entries
                        .iter()
                        .map(|e| e.card_id.clone())
                        .collect::<Vec<_>>()
                };
                assert_eq!(ids(&again), ids(&r), "{label}\n{}", out.text);
            } else {
                // MTGO merges same-name lines; compare totals per card.
                let total = |r: &Resolved| {
                    let mut m = std::collections::BTreeMap::<String, u32>::new();
                    for (o, q) in oracles(r) {
                        *m.entry(o).or_default() += q;
                    }
                    m
                };
                assert_eq!(total(&again), total(&r), "{label}\n{}", out.text);
            }
            eprintln!("{label} export {style:?}: {took:?}");
        }
    }
}

/// Resolving a 100-line list on the real catalog, cold (a fresh resolver,
/// but SQLite's page cache warm after the first run).
#[test]
#[ignore]
fn real_db_bench() {
    let Some(conn) = real_db() else { return };
    let list = parse(REAL_COMMANDER);
    // Pad to 100 lines with popular Commander cards.
    let extra: Vec<String> = conn
        .prepare(
            "SELECT name FROM cards WHERE layout = 'normal' AND legal_formats != 0
             GROUP BY oracle_id ORDER BY edhrec_rank IS NULL, edhrec_rank LIMIT 70",
        )
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    let mut text = REAL_COMMANDER.to_string();
    for n in extra.iter().take(100 - list.entries.len()) {
        text.push_str(&format!("1 {n}\n"));
    }
    let list = parse(&text);
    assert_eq!(list.entries.len(), 100);
    let mut times = Vec::new();
    for _ in 0..5 {
        let start = std::time::Instant::now();
        let r = resolve(&conn, &list).unwrap();
        times.push(start.elapsed());
        assert_eq!(r.unresolved, []);
    }
    eprintln!("resolve 100 lines: {times:?}");
}

// ------------------------------------------------------------------ csv

#[test]
fn csv_lines_pick_their_printing() {
    let conn = catalog();
    conn.execute(
        "UPDATE cards SET set_name = 'Double Masters' WHERE set_code = '2xm'",
        [],
    )
    .unwrap();
    let list = parse(
        "Quantity,Name,Edition,Number,Scryfall ID\n\
         1,whatever,,,bolt-2xm-b\n\
         1,Lightning Bolt,M10,146,gone\n\
         1,Lightning Bolt,Double Masters,,\n\
         1,Lightning Bolt,double masters,380,\n\
         1,Lightning Bolt,Double Masters,999,\n\
         1,Lightning Bolt,Unheard Of,,\n\
         1,Lightning Bolt,,,gone\n\
         1,Nothing,,,gone\n",
    );
    let r = resolve(&conn, &list).unwrap();
    let picked: Vec<(&str, bool)> = (r.entries.iter())
        .map(|e| (e.card_id.as_str(), e.printing_matched))
        .collect();
    let default = crate::search::default_printing(&conn, "o-bolt")
        .unwrap()
        .unwrap();
    assert_eq!(
        picked,
        [
            ("bolt-2xm-b", true),
            ("bolt-m10", true),
            ("bolt-2xm", true),
            ("bolt-2xm-b", true),
            ("bolt-2xm", false),
            (default.as_str(), false),
            (default.as_str(), false),
        ]
    );
    assert_eq!(r.entries[0].name, "Lightning Bolt");
    assert_eq!(r.unresolved.len(), 1);
}

#[test]
fn csv_export_format() {
    let conn = catalog();
    let deck = [
        entry(Main, "bolt-m10", "o-bolt", 4),
        entry(Main, "bolt-m10", "o-bolt", 1),
        entry(Main, "gone", "o-gone", 1),
        ExportEntry {
            finish: Some(Finish::Etched),
            ..entry(Sideboard, "fireice", "o-fireice", 2)
        },
    ];
    let out = export(&conn, Some("Burn"), &deck, Style::Csv).unwrap();
    assert_eq!(out.missing, ["gone"]);
    assert_eq!(
        out.text,
        "Quantity,Name,Set code,Set name,Collector number,Foil,Board,Scryfall ID\n\
         5,Lightning Bolt,M10,m10,146,normal,Main deck,bolt-m10\n\
         2,Fire // Ice,MH2,mh2,290,etched,Sideboard,fireice\n"
    );
    let back = parse(&out.text);
    let boards: Vec<(Board, u32)> = back.entries.iter().map(|e| (e.board, e.quantity)).collect();
    assert_eq!(boards, [(Main, 5), (Sideboard, 2)]);
}

#[test]
fn files_are_decoded() {
    let dir = std::env::temp_dir().join(format!("scrollrack-lists-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let read = |name: &str, bytes: &[u8]| {
        let path = dir.join(name);
        std::fs::write(&path, bytes).unwrap();
        read_file(&path)
    };
    let text = "Name,Quantity\nLim-Dûl's Vault,1\n";
    assert_eq!(read("a.csv", text.as_bytes()).unwrap(), text);
    let latin1: Vec<u8> = text.chars().map(|c| c as u8).collect();
    assert_eq!(read("b.CSV", &latin1).unwrap(), text);
    let units = text.encode_utf16();
    let utf16: Vec<u8> = [0xFF, 0xFE]
        .into_iter()
        .chain(units.flat_map(u16::to_le_bytes))
        .collect();
    assert_eq!(read("c.csv", &utf16).unwrap(), text);
    assert!(matches!(
        read("d.csv", b"1,Opt\n"),
        Err(FileError::NoHeader)
    ));
    assert_eq!(read("d.txt", b"1 Opt\n").unwrap(), "1 Opt\n");
    for (name, empty) in [("e.txt", " \n"), ("e.csv", "Name,Quantity\n")] {
        let read = read(name, empty.as_bytes());
        assert!(matches!(read, Err(FileError::NoCards)), "{name}");
    }
    assert!(matches!(
        read_file(&dir.join("none")),
        Err(FileError::Io(_))
    ));
    std::fs::remove_dir_all(&dir).unwrap();
}
