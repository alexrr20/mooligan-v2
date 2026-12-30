use super::*;
use crate::db;
use crate::model::color::{B, G, R, U, W};
use crate::model::{format, text};

// ---------------------------------------------------------------------------
// Integration tests against an in-memory catalog.
// ---------------------------------------------------------------------------

#[derive(Clone)]
struct Card {
    id: &'static str,
    oracle_id: Option<&'static str>,
    name: &'static str,
    layout: &'static str,
    mana_cost: Option<&'static str>,
    cmc: f64,
    type_line: &'static str,
    oracle_text: Option<&'static str>,
    power: Option<&'static str>,
    toughness: Option<&'static str>,
    loyalty: Option<&'static str>,
    defense: Option<&'static str>,
    colors: u8,
    identity: u8,
    keywords: &'static str,
    legal: &'static [&'static str],
    banned: &'static [&'static str],
    restricted: &'static [&'static str],
    set: &'static str,
    cn: &'static str,
    rarity: &'static str,
    released: &'static str,
    artist: &'static str,
    digital: bool,
    usd: Option<f64>,
    eur: Option<f64>,
    lang: &'static str,
    /// Whether the card has a `card_images` row.
    image: bool,
    faces: Vec<Face>,
    /// Any other `cards` columns, set after the insert (V3 columns).
    extra: Vec<(&'static str, Value)>,
}

use rusqlite::types::Value;

/// Shorthand for `extra` values.
fn t(s: &str) -> Value {
    Value::Text(s.to_string())
}
fn n(i: i64) -> Value {
    Value::Integer(i)
}

/// Reminder text removed, like the importer's `oracle_text_plain`.
fn plain(text: &str) -> String {
    let mut out = String::new();
    let mut depth = 0;
    for c in text.chars() {
        match c {
            '(' => depth += 1,
            ')' if depth > 0 => depth -= 1,
            _ if depth == 0 => out.push(c),
            _ => {}
        }
    }
    out.lines()
        .map(str::trim_end)
        .collect::<Vec<_>>()
        .join("\n")
        .replace(" \n", "\n")
}

/// (name, type_line, oracle_text, power, toughness, defense, colors)
type Face = (
    &'static str,
    &'static str,
    &'static str,
    Option<&'static str>,
    Option<&'static str>,
    Option<&'static str>,
    u8,
);

/// Legality bitmask for the given format keys.
fn mask(formats: &[&str]) -> u32 {
    formats
        .iter()
        .map(|f| format::bit(f).unwrap_or_else(|| panic!("unknown format {f}")))
        .fold(0, |m, b| m | b)
}

impl Default for Card {
    fn default() -> Self {
        Card {
            id: "",
            oracle_id: None,
            name: "",
            layout: "normal",
            mana_cost: None,
            cmc: 0.0,
            type_line: "",
            oracle_text: None,
            power: None,
            toughness: None,
            loyalty: None,
            defense: None,
            colors: 0,
            identity: 0,
            keywords: "[]",
            legal: &["modern", "legacy", "vintage", "commander"],
            banned: &[],
            restricted: &[],
            set: "tst",
            cn: "1",
            rarity: "common",
            released: "2020-01-01",
            artist: "Some Artist",
            digital: false,
            usd: None,
            eur: None,
            lang: "en",
            image: true,
            faces: vec![],
            extra: vec![],
        }
    }
}

fn insert(conn: &rusqlite::Connection, c: &Card) {
    conn.execute(
        "INSERT INTO cards (id, oracle_id, name, name_folded, lang, layout, mana_cost, cmc, type_line,
            oracle_text, power, toughness, loyalty, defense, colors, color_identity, keywords,
            legal_formats, banned_formats, restricted_formats, set_code, set_name,
            collector_number, rarity, released_at, artist, digital, usd, eur)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18,
            ?19, ?20, ?21, ?22, ?23, ?24, ?25, ?26, ?27, ?28, ?29)",
        rusqlite::params![
            c.id,
            c.oracle_id.or(Some(c.id)),
            c.name,
            text::fold(c.name),
            c.lang,
            c.layout,
            c.mana_cost,
            c.cmc,
            c.type_line,
            c.oracle_text,
            c.power,
            c.toughness,
            c.loyalty,
            c.defense,
            c.colors,
            c.identity,
            c.keywords,
            mask(c.legal),
            mask(c.banned),
            mask(c.restricted),
            c.set,
            c.set.to_uppercase(),
            c.cn,
            c.rarity,
            c.released,
            c.artist,
            c.digital,
            c.usd,
            c.eur,
        ],
    )
    .unwrap();
    conn.execute(
        "UPDATE cards SET oracle_text_plain = ?2, finishes = '[\"nonfoil\"]', games = '[\"paper\"]',
            frame = '2015', border_color = 'black', set_type = 'expansion', highres_image = 1
         WHERE id = ?1",
        rusqlite::params![c.id, c.oracle_text.map(plain)],
    )
    .unwrap();
    if c.digital {
        conn.execute(
            "UPDATE cards SET games = '[\"arena\"]' WHERE id = ?1",
            [c.id],
        )
        .unwrap();
    }
    for (col, v) in &c.extra {
        conn.execute(
            &format!("UPDATE cards SET {col} = ?2 WHERE id = ?1"),
            rusqlite::params![c.id, v],
        )
        .unwrap();
    }
    if c.image {
        conn.execute(
            "INSERT INTO card_images (card_id, small, normal, large, art_crop)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            rusqlite::params![
                c.id,
                format!("https://img/small/{}.jpg", c.id),
                format!("https://img/{}.jpg", c.id),
                format!("https://img/large/{}.jpg", c.id),
                format!("https://img/art/{}.jpg", c.id),
            ],
        )
        .unwrap();
    }
    for (i, (name, type_line, oracle, power, toughness, defense, colors)) in
        c.faces.iter().enumerate()
    {
        conn.execute(
            "INSERT INTO card_faces (card_id, face_index, name, name_folded, type_line, oracle_text,
                power, toughness, defense, colors, oracle_text_plain)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
            rusqlite::params![
                c.id,
                i,
                name,
                text::fold(name),
                type_line,
                oracle,
                power,
                toughness,
                defense,
                colors,
                plain(oracle)
            ],
        )
        .unwrap();
    }
}

fn fixtures() -> Vec<Card> {
    let elves = Card {
        oracle_id: Some("o-elves"),
        name: "Llanowar Elves",
        mana_cost: Some("{G}"),
        cmc: 1.0,
        type_line: "Creature — Elf Druid",
        oracle_text: Some("{T}: Add {G}."),
        power: Some("1"),
        toughness: Some("1"),
        colors: G,
        identity: G,
        ..Default::default()
    };
    vec![
        // Three printings of one Oracle card: paper 1993, paper 2018, digital 2021.
        Card {
            id: "elves-lea",
            set: "lea",
            released: "1993-08-05",
            usd: Some(40.0),
            ..elves.clone()
        },
        Card {
            id: "elves-m19",
            set: "m19",
            cn: "314",
            released: "2018-07-13",
            usd: Some(0.25),
            artist: "Chris Rahn",
            ..elves.clone()
        },
        Card {
            id: "elves-j21",
            set: "j21",
            released: "2021-08-12",
            digital: true,
            ..elves
        },
        Card {
            id: "bolt",
            name: "Lightning Bolt",
            mana_cost: Some("{R}"),
            cmc: 1.0,
            type_line: "Instant",
            oracle_text: Some("Lightning Bolt deals 3 damage to any target."),
            colors: R,
            identity: R,
            set: "lea",
            cn: "161",
            released: "1993-08-05",
            usd: Some(2.0),
            eur: Some(1.5),
            artist: "Christopher Rush",
            ..Default::default()
        },
        Card {
            id: "counterspell",
            name: "Counterspell",
            mana_cost: Some("{U}{U}"),
            cmc: 2.0,
            type_line: "Instant",
            oracle_text: Some("Counter target spell."),
            colors: U,
            identity: U,
            rarity: "uncommon",
            set: "mh2",
            cn: "267",
            released: "2021-06-18",
            legal: &["modern", "legacy", "vintage", "commander", "pauper"],
            usd: Some(1.0),
            ..Default::default()
        },
        Card {
            id: "azcharm",
            name: "Azorius Charm",
            mana_cost: Some("{W}{U}"),
            cmc: 2.0,
            type_line: "Instant",
            oracle_text: Some(
                "Choose one —\n• You gain life equal to the total power of attacking creatures you control.",
            ),
            colors: W | U,
            identity: W | U,
            rarity: "uncommon",
            set: "rtr",
            released: "2012-10-05",
            ..Default::default()
        },
        Card {
            id: "solring",
            name: "Sol Ring",
            mana_cost: Some("{1}"),
            cmc: 1.0,
            type_line: "Artifact",
            oracle_text: Some("{T}: Add {C}{C}."),
            rarity: "uncommon",
            set: "c21",
            released: "2021-04-23",
            // Banned in one format, restricted in another.
            legal: &["commander"],
            banned: &["legacy"],
            restricted: &["vintage"],
            usd: Some(1.5),
            ..Default::default()
        },
        Card {
            id: "wurmcoil",
            name: "Wurmcoil Engine",
            mana_cost: Some("{6}"),
            cmc: 6.0,
            type_line: "Artifact Creature — Phyrexian Wurm",
            oracle_text: Some(
                "Deathtouch, lifelink\nWhen Wurmcoil Engine dies, create two 3/3 colorless Phyrexian Wurm artifact creature tokens.",
            ),
            power: Some("6"),
            toughness: Some("6"),
            keywords: r#"["Deathtouch","Lifelink"]"#,
            rarity: "mythic",
            set: "som",
            released: "2011-10-01",
            usd: Some(12.0),
            ..Default::default()
        },
        Card {
            id: "delver",
            name: "Delver of Secrets // Insectile Aberration",
            layout: "transform",
            mana_cost: Some("{U}"),
            cmc: 1.0,
            type_line: "Creature — Human Wizard // Creature — Human Insect",
            oracle_text: Some(
                "At the beginning of your upkeep, look at the top card of your library.\n//\nFlying",
            ),
            // Scryfall gives transform cards no top-level stats; the importer
            // copies the front face's.
            power: Some("1"),
            toughness: Some("1"),
            colors: U,
            identity: U,
            keywords: r#"["Flying","Transform"]"#,
            set: "isd",
            released: "2011-09-30",
            faces: vec![
                (
                    "Delver of Secrets",
                    "Creature — Human Wizard",
                    "At the beginning of your upkeep, look at the top card of your library.",
                    Some("1"),
                    Some("1"),
                    None,
                    U,
                ),
                (
                    "Insectile Aberration",
                    "Creature — Human Insect",
                    "Flying",
                    Some("3"),
                    Some("2"),
                    None,
                    U,
                ),
            ],
            ..Default::default()
        },
        Card {
            id: "fireice",
            name: "Fire // Ice",
            layout: "split",
            mana_cost: Some("{1}{R} // {1}{U}"),
            cmc: 4.0,
            type_line: "Instant // Instant",
            oracle_text: Some(
                "Fire deals 2 damage divided as you choose among one or two targets.\n//\nTap target permanent.\nDraw a card.",
            ),
            colors: U | R,
            identity: U | R,
            rarity: "uncommon",
            set: "apc",
            released: "2001-06-04",
            faces: vec![
                (
                    "Fire",
                    "Instant",
                    "Fire deals 2 damage divided as you choose among one or two targets.",
                    None,
                    None,
                    None,
                    R,
                ),
                (
                    "Ice",
                    "Instant",
                    "Tap target permanent.\nDraw a card.",
                    None,
                    None,
                    None,
                    U,
                ),
            ],
            ..Default::default()
        },
        Card {
            id: "goyf",
            name: "Tarmogoyf",
            mana_cost: Some("{1}{G}"),
            cmc: 2.0,
            type_line: "Creature — Lhurgoyf",
            oracle_text: Some(
                "Tarmogoyf's power is equal to the number of card types among cards in all graveyards and its toughness is equal to that number plus 1.",
            ),
            power: Some("*"),
            toughness: Some("1+*"),
            colors: G,
            identity: G,
            rarity: "mythic",
            set: "mm2",
            released: "2015-05-22",
            usd: Some(20.0),
            ..Default::default()
        },
        Card {
            id: "qbeast",
            name: "Questing Beast",
            mana_cost: Some("{2}{G}{G}"),
            cmc: 4.0,
            type_line: "Legendary Creature — Beast",
            oracle_text: Some("Vigilance, deathtouch, haste"),
            power: Some("4"),
            toughness: Some("4"),
            colors: G,
            identity: G,
            keywords: r#"["Vigilance","Deathtouch","Haste"]"#,
            rarity: "mythic",
            set: "eld",
            released: "2019-10-04",
            legal: &["modern", "legacy", "vintage", "commander", "historic"],
            ..Default::default()
        },
        Card {
            id: "atraxa",
            name: "Atraxa, Praetors' Voice",
            mana_cost: Some("{G}{W}{U}{B}"),
            cmc: 4.0,
            type_line: "Legendary Creature — Phyrexian Angel Horror",
            oracle_text: Some(
                "Flying, vigilance, deathtouch, lifelink\nAt the beginning of your end step, proliferate.",
            ),
            power: Some("4"),
            toughness: Some("4"),
            colors: W | U | B | G,
            identity: W | U | B | G,
            keywords: r#"["Flying","Vigilance","Deathtouch","Lifelink","Proliferate"]"#,
            rarity: "mythic",
            set: "c16",
            released: "2016-11-11",
            ..Default::default()
        },
        Card {
            id: "liliana",
            name: "Liliana of the Veil",
            mana_cost: Some("{1}{B}{B}"),
            cmc: 3.0,
            type_line: "Legendary Planeswalker — Liliana",
            oracle_text: Some("+1: Each player discards a card."),
            loyalty: Some("3"),
            colors: B,
            identity: B,
            rarity: "mythic",
            set: "isd",
            released: "2011-09-30",
            ..Default::default()
        },
        Card {
            id: "daretti",
            name: "Daretti, Scrap Savant",
            mana_cost: Some("{3}{R}"),
            cmc: 4.0,
            type_line: "Legendary Planeswalker — Daretti",
            oracle_text: Some(
                "+2: Discard up to two cards, then draw that many cards.\nDaretti, Scrap Savant can be your commander.",
            ),
            loyalty: Some("3"),
            colors: R,
            identity: R,
            rarity: "mythic",
            set: "c14",
            released: "2014-11-07",
            ..Default::default()
        },
        Card {
            // Red card whose identity includes W and B (hybrid in text).
            id: "alesha",
            name: "Alesha, Who Smiles at Death",
            mana_cost: Some("{2}{R}"),
            cmc: 3.0,
            type_line: "Legendary Creature — Human Warrior",
            oracle_text: Some("First strike\nWhenever Alesha attacks, you may pay {W/B}{W/B}."),
            power: Some("3"),
            toughness: Some("2"),
            colors: R,
            identity: R | W | B,
            keywords: r#"["First strike"]"#,
            rarity: "rare",
            set: "frf",
            released: "2015-01-23",
            artist: "Anastasia Ovchinnikova",
            ..Default::default()
        },
        Card {
            id: "emeria",
            name: "Emeria's Call // Emeria, Shattered Skyclave",
            layout: "modal_dfc",
            mana_cost: Some("{4}{W}{W}{W} // "),
            cmc: 7.0,
            type_line: "Sorcery // Land",
            oracle_text: Some(
                "Create two 4/4 white Angel Warrior creature tokens with flying.\n//\nAs Emeria, Shattered Skyclave enters, you may pay 3 life.",
            ),
            colors: W,
            identity: W,
            rarity: "mythic",
            set: "znr",
            released: "2020-09-25",
            faces: vec![
                (
                    "Emeria's Call",
                    "Sorcery",
                    "Create two 4/4 white Angel Warrior creature tokens with flying.",
                    None,
                    None,
                    None,
                    W,
                ),
                (
                    "Emeria, Shattered Skyclave",
                    "Land",
                    "As Emeria, Shattered Skyclave enters, you may pay 3 life.",
                    None,
                    None,
                    None,
                    0,
                ),
            ],
            ..Default::default()
        },
        Card {
            id: "bears",
            name: "Grizzly Bears",
            mana_cost: Some("{1}{G}"),
            cmc: 2.0,
            type_line: "Creature — Bear",
            power: Some("2"),
            toughness: Some("2"),
            colors: G,
            identity: G,
            set: "lea",
            released: "1993-08-05",
            ..Default::default()
        },
        Card {
            id: "goblin-token",
            name: "Goblin",
            layout: "token",
            type_line: "Token Creature — Goblin",
            power: Some("1"),
            toughness: Some("1"),
            colors: R,
            identity: R,
            set: "tm19",
            released: "2018-07-13",
            ..Default::default()
        },
        Card {
            // Ligature in the name; no `card_images` row.
            id: "vial",
            name: "Æther Vial",
            mana_cost: Some("{1}"),
            cmc: 1.0,
            type_line: "Artifact",
            oracle_text: Some(
                "At the beginning of your upkeep, you may put a charge counter on Æther Vial.\n{T}: You may put a creature card with mana value equal to the number of charge counters on Æther Vial from your hand onto the battlefield.",
            ),
            rarity: "uncommon",
            set: "dst",
            released: "2004-02-06",
            image: false,
            ..Default::default()
        },
        Card {
            // Accented name.
            id: "vault",
            name: "Lim-Dûl's Vault",
            mana_cost: Some("{U}{B}"),
            cmc: 2.0,
            type_line: "Instant",
            oracle_text: Some(
                "Look at the top five cards of your library. As many times as you choose, you may pay 1 life, put those cards on the bottom of your library in any order, then look at the top five cards of your library. Then shuffle and put the last cards you looked at this way on top.",
            ),
            colors: U | B,
            identity: U | B,
            rarity: "uncommon",
            set: "all",
            released: "1996-06-10",
            legal: &["legacy", "vintage", "commander"],
            ..Default::default()
        },
        Card {
            // Battle: defense on the front face, copied to the top level.
            id: "innistrad",
            name: "Invasion of Innistrad // Deluge of the Dead",
            layout: "transform",
            mana_cost: Some("{2}{B}{B}"),
            cmc: 4.0,
            type_line: "Battle — Siege // Enchantment",
            oracle_text: Some(
                "When Invasion of Innistrad enters, target creature an opponent controls gets -13/-13 until end of turn.\n//\nWhen Deluge of the Dead enters, create two 2/2 black Zombie creature tokens.",
            ),
            defense: Some("5"),
            colors: B,
            identity: B,
            rarity: "mythic",
            set: "mom",
            released: "2023-04-21",
            faces: vec![
                (
                    "Invasion of Innistrad",
                    "Battle — Siege",
                    "When Invasion of Innistrad enters, target creature an opponent controls gets -13/-13 until end of turn.",
                    None,
                    None,
                    Some("5"),
                    B,
                ),
                (
                    "Deluge of the Dead",
                    "Enchantment",
                    "When Deluge of the Dead enters, create two 2/2 black Zombie creature tokens.",
                    None,
                    None,
                    None,
                    B,
                ),
            ],
            ..Default::default()
        },
        Card {
            id: "elves-ja",
            oracle_id: Some("o-elves-ja-only"),
            name: "Japanese Thing",
            type_line: "Instant",
            lang: "ja",
            set: "war",
            released: "2019-05-03",
            ..Default::default()
        },
    ]
}

fn catalog() -> rusqlite::Connection {
    let conn = db::open_in_memory().unwrap();
    for c in fixtures() {
        insert(&conn, &c);
    }
    conn
}

fn names_with(conn: &rusqlite::Connection, q: &str, opts: &SearchOptions) -> Vec<String> {
    search(conn, q, opts)
        .unwrap_or_else(|e| panic!("{q}: {e}"))
        .cards
        .into_iter()
        .map(|c| c.name)
        .collect()
}

/// Sorted names of the default (one per card) search.
fn names(conn: &rusqlite::Connection, q: &str) -> Vec<String> {
    let mut v = names_with(conn, q, &SearchOptions::default());
    v.sort();
    v
}

#[track_caller]
fn check(conn: &rusqlite::Connection, q: &str, expected: &[&str]) {
    let mut expected: Vec<String> = expected.iter().map(|s| s.to_string()).collect();
    expected.sort();
    assert_eq!(names(conn, q), expected, "query: {q}");
}

const DELVER: &str = "Delver of Secrets // Insectile Aberration";
const EMERIA: &str = "Emeria's Call // Emeria, Shattered Skyclave";
const ATRAXA: &str = "Atraxa, Praetors' Voice";
const ALESHA: &str = "Alesha, Who Smiles at Death";
const DARETTI: &str = "Daretti, Scrap Savant";
const VIAL: &str = "Æther Vial";
const VAULT: &str = "Lim-Dûl's Vault";
const INVASION: &str = "Invasion of Innistrad // Deluge of the Dead";

#[test]
fn name_search() {
    let db = catalog();
    check(&db, "bolt", &["Lightning Bolt"]);
    check(&db, "BOLT LIGHTNING", &["Lightning Bolt"]);
    check(&db, r#""lightning bolt""#, &["Lightning Bolt"]);
    check(&db, r#""bolt lightning""#, &[]);
    // Face name substring of a multi-faced card.
    check(&db, "aberration", &[DELVER]);
    // "Voice" contains "ice" too.
    check(&db, "ice", &["Fire // Ice", ATRAXA]);
}

#[test]
fn names_ignore_case_accents_and_ligatures() {
    let db = catalog();
    check(&db, "aether", &[VIAL]);
    check(&db, "Æther", &[VIAL]);
    check(&db, "ÆTHER VIAL", &[VIAL]);
    check(&db, "æther", &[VIAL]);
    check(&db, "name:aether", &[VIAL]);
    check(&db, "lim-dul", &[VAULT]);
    check(&db, "LIM-DÛL", &[VAULT]);
    check(&db, r#""dul's vault""#, &[VAULT]);
    check(&db, r#"!"aether vial""#, &[VIAL]);
    check(&db, r#"!"Æther Vial""#, &[VIAL]);
    check(&db, r#"!"lim-dul's vault""#, &[VAULT]);
    check(&db, r#"!"LIM-DÛL'S VAULT""#, &[VAULT]);
    check(&db, r#"!"lim-dul""#, &[]);
    // Face names, folded too.
    check(&db, r#"!"DELUGE of the dead""#, &[INVASION]);
    check(
        &db,
        "-aether t:artifact c:c",
        &["Sol Ring", "Wurmcoil Engine"],
    );
    // `~` still substitutes the real (unfolded) name.
    check(&db, r#"o:"counters on ~ from""#, &[VIAL]);
}

#[test]
fn exact_name() {
    let db = catalog();
    check(&db, "!\"lightning bolt\"", &["Lightning Bolt"]);
    check(&db, "!bolt", &[]);
    check(&db, "!fire", &["Fire // Ice"]);
    check(&db, "!ICE", &["Fire // Ice"]);
    check(&db, r#"!"fire // ice""#, &["Fire // Ice"]);
    check(&db, r#"!"Insectile Aberration""#, &[DELVER]);
    check(&db, r#"-!"Llanowar Elves" t:elf"#, &[]);
}

#[test]
fn boolean_logic() {
    let db = catalog();
    // (instant AND red) OR artifact
    check(
        &db,
        "t:instant c:r or t:artifact",
        &[
            "Lightning Bolt",
            "Fire // Ice",
            "Sol Ring",
            "Wurmcoil Engine",
            VIAL,
        ],
    );
    // instant AND (red OR artifact)
    check(
        &db,
        "t:instant (c:r or t:artifact)",
        &["Lightning Bolt", "Fire // Ice"],
    );
    check(&db, "t:creature -c:g", &[DELVER, "Wurmcoil Engine", ALESHA]);
    check(
        &db,
        "t:creature -(c:g or c:u)",
        &["Wurmcoil Engine", ALESHA],
    );
    check(
        &db,
        "t:instant and c:u",
        &["Counterspell", "Azorius Charm", "Fire // Ice", VAULT],
    );
}

#[test]
fn colors_superset_by_default() {
    let db = catalog();
    check(
        &db,
        "c:u",
        &[
            "Counterspell",
            "Azorius Charm",
            DELVER,
            "Fire // Ice",
            ATRAXA,
            VAULT,
        ],
    );
    check(
        &db,
        "c:blue",
        &[
            "Counterspell",
            "Azorius Charm",
            DELVER,
            "Fire // Ice",
            ATRAXA,
            VAULT,
        ],
    );
    check(&db, "c:wu", &["Azorius Charm", ATRAXA]);
    check(&db, "c:azorius", &["Azorius Charm", ATRAXA]);
    check(&db, "c>=uw", &["Azorius Charm", ATRAXA]);
    check(&db, "c>wu", &[ATRAXA]);
    check(&db, "c=u", &["Counterspell", DELVER]);
    check(&db, "c=wu", &["Azorius Charm"]);
    check(
        &db,
        "c<=wu",
        &[
            "Counterspell",
            "Azorius Charm",
            DELVER,
            "Sol Ring",
            "Wurmcoil Engine",
            "Japanese Thing",
            EMERIA,
            VIAL,
        ],
    );
    check(
        &db,
        "c<wu",
        &[
            "Counterspell",
            DELVER,
            "Sol Ring",
            "Wurmcoil Engine",
            "Japanese Thing",
            EMERIA,
            VIAL,
        ],
    );
    // c:r on a red card with a wider identity.
    check(
        &db,
        "c:r",
        &["Lightning Bolt", "Fire // Ice", DARETTI, ALESHA],
    );
    check(&db, "c!=g c:g", &[ATRAXA]);
}

#[test]
fn colorless_and_multicolor() {
    let db = catalog();
    // Emeria's back face is a colorless land: per-face colors, like
    // Scryfall (`mv=3 c=c` counts such DFCs).
    check(
        &db,
        "c:c",
        &[
            "Sol Ring",
            "Wurmcoil Engine",
            "Japanese Thing",
            VIAL,
            EMERIA,
        ],
    );
    check(
        &db,
        "c:colorless t:artifact",
        &["Sol Ring", "Wurmcoil Engine", VIAL],
    );
    check(
        &db,
        "c=c t:artifact",
        &["Sol Ring", "Wurmcoil Engine", VIAL],
    );
    check(&db, "c!=c t:artifact", &[]);
    check(&db, "c:m", &["Azorius Charm", "Fire // Ice", ATRAXA, VAULT]);
    check(
        &db,
        "c>=m",
        &["Azorius Charm", "Fire // Ice", ATRAXA, VAULT],
    );
    check(
        &db,
        "id:m",
        &["Azorius Charm", "Fire // Ice", ATRAXA, ALESHA, VAULT],
    );
    check(
        &db,
        "c!=m t:legendary",
        &["Questing Beast", "Liliana of the Veil", DARETTI, ALESHA],
    );
}

#[test]
fn identity_subset_by_default() {
    let db = catalog();
    // id: is "fits in a deck with this identity": colorless cards always qualify.
    check(
        &db,
        "id:r",
        &[
            "Lightning Bolt",
            DARETTI,
            "Sol Ring",
            "Wurmcoil Engine",
            "Japanese Thing",
            VIAL,
        ],
    );
    check(
        &db,
        "id<=r",
        &[
            "Lightning Bolt",
            DARETTI,
            "Sol Ring",
            "Wurmcoil Engine",
            "Japanese Thing",
            VIAL,
        ],
    );
    check(
        &db,
        "id:mardu -c:c",
        &[
            "Lightning Bolt",
            DARETTI,
            ALESHA,
            "Liliana of the Veil",
            INVASION,
        ],
    );
    check(
        &db,
        "id:rwb -c:c",
        &[
            "Lightning Bolt",
            DARETTI,
            ALESHA,
            "Liliana of the Veil",
            INVASION,
        ],
    );
    // >= means superset, like c:
    check(
        &db,
        "id>=r",
        &["Lightning Bolt", "Fire // Ice", DARETTI, ALESHA],
    );
    check(&db, "id=r", &["Lightning Bolt", DARETTI]);
    check(&db, "id>r", &["Fire // Ice", ALESHA]);
    check(
        &db,
        "ci:c",
        &["Sol Ring", "Wurmcoil Engine", "Japanese Thing", VIAL],
    );
    check(&db, "identity:esper t:legendary", &["Liliana of the Veil"]);
    check(
        &db,
        "id<abzan c:g",
        &[
            "Llanowar Elves",
            "Tarmogoyf",
            "Questing Beast",
            "Grizzly Bears",
        ],
    );
}

#[test]
fn numbers_and_star_stats() {
    let db = catalog();
    check(&db, "cmc=1 t:creature", &["Llanowar Elves", DELVER]);
    check(&db, "mv>=6", &["Wurmcoil Engine", EMERIA]);
    check(
        &db,
        "manavalue:2 t:creature",
        &["Tarmogoyf", "Grizzly Bears"],
    );
    // Delver qualifies via its back face; Tarmogoyf (*) never compares.
    check(
        &db,
        "pow>=3",
        &[DELVER, "Wurmcoil Engine", "Questing Beast", ATRAXA, ALESHA],
    );
    check(&db, "pow=1", &["Llanowar Elves", DELVER]);
    check(
        &db,
        "tou>1",
        &[
            DELVER,
            "Wurmcoil Engine",
            "Questing Beast",
            ATRAXA,
            ALESHA,
            "Grizzly Bears",
        ],
    );
    check(&db, "tou<=1 t:creature", &["Llanowar Elves", DELVER]);
    // Negation is the exact complement: '*' creatures are not "pow>=0".
    check(&db, "t:creature -pow>=0", &["Tarmogoyf"]);
    check(&db, "loy=3", &["Liliana of the Veil", DARETTI]);
    check(&db, "loyalty>3", &[]);
    check(&db, "usd<1", &["Llanowar Elves"]);
    check(
        &db,
        "usd>=12",
        &["Wurmcoil Engine", "Tarmogoyf", "Llanowar Elves"],
    );
    check(&db, "eur>1", &["Lightning Bolt"]);
    check(
        &db,
        "-usd>=0 t:instant",
        &["Azorius Charm", "Fire // Ice", "Japanese Thing", VAULT],
    );
}

#[test]
fn defense() {
    let db = catalog();
    check(&db, "def=5", &[INVASION]);
    check(&db, "defense>=5", &[INVASION]);
    check(&db, "def>5", &[]);
    check(&db, "def<=5 t:battle", &[INVASION]);
    check(&db, "t:battle -def>=0", &[]);
    // No defense never compares, so the complement has every non-battle.
    check(
        &db,
        "-def>=0 t:artifact",
        &["Sol Ring", "Wurmcoil Engine", VIAL],
    );
    check(&db, "is:permanent t:battle", &[INVASION]);
    // Defense only on a face (as Scryfall sends it) still matches.
    insert(
        &db,
        &Card {
            id: "face-only",
            name: "Front // Back",
            layout: "transform",
            type_line: "Battle — Siege // Creature",
            faces: vec![
                ("Front", "Battle — Siege", "", None, None, Some("4"), 0),
                ("Back", "Creature", "", Some("2"), Some("2"), None, 0),
            ],
            ..Default::default()
        },
    );
    check(&db, "def=4", &["Front // Back"]);
    check(&db, "t:battle -def>=5", &["Front // Back"]);
}

#[test]
fn images_from_card_images() {
    let db = catalog();
    let opts = SearchOptions {
        limit: 100,
        all_prints: true,
        ..Default::default()
    };
    let r = search(&db, "aether or bolt", &opts).unwrap().cards;
    let images: Vec<_> = r
        .iter()
        .map(|c| (c.id.as_str(), c.image_normal.as_deref()))
        .collect();
    assert_eq!(
        images,
        // Names sort on their folded form ("aethervial").
        [("vial", None), ("bolt", Some("https://img/bolt.jpg"))]
    );
    let r = search(&db, "!aether", &SearchOptions::default())
        .unwrap()
        .cards;
    assert!(r.is_empty());
    let r = search(&db, r#"!"aether vial""#, &SearchOptions::default())
        .unwrap()
        .cards;
    assert_eq!(r.len(), 1);
    assert_eq!(r[0].image_normal, None);
}

#[test]
fn year_rarity_set_number_artist_lang() {
    let db = catalog();
    check(
        &db,
        "year<2000",
        &["Llanowar Elves", "Lightning Bolt", "Grizzly Bears", VAULT],
    );
    check(
        &db,
        "year=2011",
        &["Wurmcoil Engine", DELVER, "Liliana of the Veil"],
    );
    check(&db, "year:2011 -t:creature", &["Liliana of the Veil"]);
    check(
        &db,
        "year>2020",
        &["Llanowar Elves", "Counterspell", "Sol Ring", INVASION],
    );
    check(&db, "year<=2001 year>=2001", &["Fire // Ice"]);
    check(
        &db,
        "year!=2011 year<2012",
        &[
            "Llanowar Elves",
            "Lightning Bolt",
            "Grizzly Bears",
            "Fire // Ice",
            VIAL,
            VAULT,
        ],
    );

    check(
        &db,
        "r:mythic t:creature",
        &["Wurmcoil Engine", "Tarmogoyf", "Questing Beast", ATRAXA],
    );
    check(
        &db,
        "r>=rare t:creature",
        &[
            "Wurmcoil Engine",
            "Tarmogoyf",
            "Questing Beast",
            ATRAXA,
            ALESHA,
        ],
    );
    check(&db, "r>uncommon -r:m", &[ALESHA]);
    check(
        &db,
        "rarity<u t:instant",
        &["Lightning Bolt", "Japanese Thing"],
    );
    check(&db, "r<=c t:instant", &["Lightning Bolt", "Japanese Thing"]);
    check(
        &db,
        "r!=common t:instant",
        &["Counterspell", "Azorius Charm", "Fire // Ice", VAULT],
    );

    check(
        &db,
        "s:lea",
        &["Llanowar Elves", "Lightning Bolt", "Grizzly Bears"],
    );
    check(&db, "e:LEA t:instant", &["Lightning Bolt"]);
    check(&db, "set:isd edition:isd", &[DELVER, "Liliana of the Veil"]);
    check(&db, "cn:161", &["Lightning Bolt"]);
    check(&db, "number>200", &["Llanowar Elves", "Counterspell"]);
    check(&db, "a:rahn", &["Llanowar Elves"]);
    check(&db, r#"artist:"christopher rush""#, &["Lightning Bolt"]);
    check(&db, "lang:ja", &["Japanese Thing"]);
}

#[test]
fn oracle_type_keyword() {
    let db = catalog();
    check(&db, r#"o:"draw a card""#, &["Fire // Ice"]);
    check(&db, "oracle:proliferate", &[ATRAXA]);
    check(
        &db,
        "t:legendary t:creature",
        &["Questing Beast", ATRAXA, ALESHA],
    );
    check(&db, r#"type:"human insect""#, &[DELVER]);
    check(&db, "t:land", &[EMERIA]);
    // `~` is the card's name, or a face's name.
    check(&db, r#"o:"~ deals 3""#, &["Lightning Bolt"]);
    check(&db, r#"o:"when ~ dies""#, &["Wurmcoil Engine"]);
    check(&db, r#"o:"~ deals 2""#, &["Fire // Ice"]);
    check(&db, r#"o:"~ can be your commander""#, &[DARETTI]);
    check(&db, r#"o:"~'s power""#, &["Tarmogoyf"]);
    check(&db, "kw:flying", &[DELVER, ATRAXA]);
    check(
        &db,
        "keyword:DEATHTOUCH",
        &["Wurmcoil Engine", "Questing Beast", ATRAXA],
    );
    check(&db, r#"kw:"first strike""#, &[ALESHA]);
    // Exact keyword match, not substring.
    check(&db, "kw:fly", &[]);
    check(&db, "kw:strike", &[]);
}

#[test]
fn like_wildcards_are_literal() {
    let db = catalog();
    check(&db, "o:%", &[]);
    // Names match on letters and digits, so these have nothing to search.
    for q in ["_", "%", "!%", "!_"] {
        assert!(
            matches!(
                search(&db, q, &SearchOptions::default()),
                Err(Error::Parse(_))
            ),
            "{q}"
        );
    }
    check(&db, r#"o:"'; DROP TABLE cards; --""#, &[]);
    check(&db, "bolt", &["Lightning Bolt"]);
}

#[test]
fn legalities() {
    let db = catalog();
    // Restricted counts as legal for f:.
    check(
        &db,
        "f:vintage t:artifact",
        &["Sol Ring", "Wurmcoil Engine", VIAL],
    );
    check(&db, "f:legacy t:artifact", &["Wurmcoil Engine", VIAL]);
    check(&db, "banned:legacy", &["Sol Ring"]);
    check(&db, "restricted:vintage", &["Sol Ring"]);
    check(&db, "legal:pauper", &["Counterspell"]);
    check(&db, "format:historic", &["Questing Beast"]);
    check(&db, "f:standard", &[]);
    check(
        &db,
        "f:edh t:artifact",
        &["Sol Ring", "Wurmcoil Engine", VIAL],
    );
    check(&db, "-f:modern t:artifact", &["Sol Ring"]);
    // Sol Ring: banned in legacy, restricted in vintage, legal in commander.
    check(&db, "banned:legacy restricted:vintage", &["Sol Ring"]);
    check(&db, "f:vintage restricted:vintage", &["Sol Ring"]);
    check(&db, "-banned:legacy t:artifact", &["Wurmcoil Engine", VIAL]);
    check(
        &db,
        "-restricted:vintage t:artifact",
        &["Wurmcoil Engine", VIAL],
    );
    check(
        &db,
        "banned:vintage or restricted:legacy or banned:commander",
        &[],
    );
    check(&db, "f:commander -f:modern", &["Sol Ring", VAULT]);
    check(&db, "f:pdh", &[]);
}

#[test]
fn is_flags() {
    let db = catalog();
    check(&db, "is:dfc", &[DELVER, EMERIA, INVASION]);
    check(&db, "is:mdfc", &[EMERIA]);
    check(&db, "is:transform", &[DELVER, INVASION]);
    check(&db, "is:split", &["Fire // Ice"]);
    check(
        &db,
        "not:split t:instant c:u",
        &["Counterspell", "Azorius Charm", VAULT],
    );
    check(
        &db,
        "is:commander",
        &["Questing Beast", ATRAXA, ALESHA, DARETTI],
    );
    check(&db, "is:vanilla", &["Grizzly Bears"]);
    check(&db, "is:permanent c:u", &[DELVER, ATRAXA]);
    check(&db, "is:digital", &["Llanowar Elves"]);
}

#[test]
fn extras_hidden_by_default() {
    let db = catalog();
    check(&db, "t:goblin", &[]);
    check(&db, "t:goblin include:extras", &["Goblin"]);
    check(&db, "include:extras t:token", &["Goblin"]);
    // The flag is query-wide, even inside an OR.
    check(&db, "t:goblin or include:extras", &["Goblin"]);
    // 23 rows, 3 of them printings of the same card.
    assert_eq!(names(&db, "include:extras").len(), 21);
    assert_eq!(
        names(&db, "-include:extras t:creature or include:extras"),
        names(&db, "t:creature include:extras")
    );
}

#[test]
fn one_row_per_oracle_card_prefers_paper_then_newest() {
    let db = catalog();
    let r = search(&db, "!\"llanowar elves\"", &SearchOptions::default())
        .unwrap()
        .cards;
    assert_eq!(r.len(), 1);
    assert_eq!(r[0].id, "elves-m19");
    assert_eq!(r[0].set_code, "m19");
    assert_eq!(r[0].collector_number, "314");
    assert_eq!(r[0].oracle_id.as_deref(), Some("o-elves"));
    assert_eq!(r[0].mana_cost.as_deref(), Some("{G}"));
    assert_eq!(r[0].type_line.as_deref(), Some("Creature — Elf Druid"));
    assert_eq!(
        r[0].image_normal.as_deref(),
        Some("https://img/elves-m19.jpg")
    );

    // The representative printing is chosen among *matching* printings.
    let r = search(&db, "elves s:lea", &SearchOptions::default())
        .unwrap()
        .cards;
    assert_eq!(
        r.iter().map(|c| c.id.as_str()).collect::<Vec<_>>(),
        ["elves-lea"]
    );
    let r = search(&db, "elves is:digital", &SearchOptions::default())
        .unwrap()
        .cards;
    assert_eq!(
        r.iter().map(|c| c.id.as_str()).collect::<Vec<_>>(),
        ["elves-j21"]
    );
}

#[test]
fn all_prints_ordered_by_name_then_preference() {
    let db = catalog();
    let opts = SearchOptions {
        limit: 100,
        all_prints: true,
        ..Default::default()
    };
    let r = search(&db, "elves or bears", &opts).unwrap().cards;
    assert_eq!(
        r.iter().map(|c| c.id.as_str()).collect::<Vec<_>>(),
        // Within a name: Scryfall's default preference (paper before
        // digital), then newest.
        ["bears", "elves-m19", "elves-lea", "elves-j21"]
    );
}

#[test]
fn ordering_and_limit() {
    let db = catalog();
    let all = names_with(&db, "t:creature", &SearchOptions::default());
    let mut sorted = all.clone();
    sorted.sort_by_key(|s| s.to_lowercase());
    assert_eq!(all, sorted);
    assert_eq!(all.len(), 8);
    let two = names_with(
        &db,
        "t:creature",
        &SearchOptions {
            limit: 2,
            all_prints: false,
            ..Default::default()
        },
    );
    assert_eq!(two, all[..2]);
    assert!(
        names_with(
            &db,
            "t:creature",
            &SearchOptions {
                limit: 0,
                all_prints: false,
                ..Default::default()
            }
        )
        .is_empty()
    );
}

#[test]
fn blank_query_and_errors() {
    let db = catalog();
    assert!(
        search(&db, "  ", &SearchOptions::default())
            .unwrap()
            .cards
            .is_empty()
    );
    match search(&db, "t:elf c:xyz", &SearchOptions::default()) {
        Err(Error::Parse(e)) => assert_eq!(e.offset, 8),
        other => panic!("{other:?}"),
    }
}

/// Timings against the real catalog, if imported. Run with
/// `cargo test --release -p scrollrack-core real_db_bench -- --ignored --nocapture`.
#[test]
#[ignore]
fn real_db_bench() {
    let path = std::env::var("SCROLLRACK_DB")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|_| {
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data/scrollrack.sqlite")
        });
    if !path.exists() {
        eprintln!("no database at {}", path.display());
        return;
    }
    let conn = db::open_read_only(&path).unwrap();
    let queries = std::env::var("BENCH_QUERIES").unwrap_or_else(|_| {
        [
            "bolt",
            "t:creature",
            "t:creature c:g cmc<=3",
            r#"o:"draw a card" c:u"#,
            r#"o:"when ~ enters""#,
            "f:pauper t:instant c:r",
            "banned:commander",
            "id:esper t:legendary t:creature",
            "kw:flying t:dragon",
            "pow>=10",
            "is:commander id:c",
            r#"!"lightning bolt""#,
            "include:extras",
            "aether",
            "def>=5",
            "f:vintage restricted:vintage",
        ]
        .join("\n")
    });
    for q in queries.lines() {
        let opts = SearchOptions {
            limit: 25,
            all_prints: false,
            ..Default::default()
        };
        let mut times = Vec::new();
        let mut n = 0;
        for _ in 0..5 {
            let t = std::time::Instant::now();
            n = search(&conn, q, &opts).unwrap().cards.len();
            times.push(t.elapsed());
        }
        times.sort();
        eprintln!(
            "{:>8.1?} median {:>8.1?} min  {n:>3} rows  {q}",
            times[2], times[0]
        );
        if std::env::var("BENCH_PLAN").is_ok() {
            let Built { sql, params, .. } = build_query(&parse(q).unwrap(), &opts);
            eprintln!("{sql}\n{params:?}");
            let mut stmt = conn.prepare(&format!("EXPLAIN QUERY PLAN {sql}")).unwrap();
            let rows = stmt
                .query_map(rusqlite::params_from_iter(params), |r| {
                    r.get::<_, String>(3)
                })
                .unwrap();
            for r in rows {
                eprintln!("  {}", r.unwrap());
            }
        }
    }
}

#[test]
fn names_match_on_letters_and_digits_only() {
    let db = db::open_in_memory().unwrap();
    for (id, name) in [
        ("ysh", "Y'shtola, Night's Blessed"),
        ("ysh2", "Y’shtola Rhul"),
        ("jhoira", "Jhoira's Familiar"),
        ("scroll", "All-Fates Scroll"),
        ("arrows", "Borrowing 100,000 Arrows"),
    ] {
        insert(
            &db,
            &Card {
                id,
                name,
                ..Card::default()
            },
        );
    }
    let both = ["Y'shtola, Night's Blessed", "Y’shtola Rhul"];
    check(&db, "yshtola", &both);
    check(&db, "y'shtola", &both);
    check(&db, "y’shtola", &both);
    check(&db, "Y'SHTOLA", &both);
    check(&db, "nights blessed", &["Y'shtola, Night's Blessed"]);
    check(
        &db,
        r#"!"yshtola, nights blessed""#,
        &["Y'shtola, Night's Blessed"],
    );
    check(
        &db,
        r#"!"Y’shtola, Night’s Blessed""#,
        &["Y'shtola, Night's Blessed"],
    );
    check(&db, "jhoiras", &["Jhoira's Familiar"]);
    check(&db, "name:jhoira's", &["Jhoira's Familiar"]);
    // Hyphens, spaces and other punctuation are skipped on both sides.
    check(&db, "allfates", &["All-Fates Scroll"]);
    check(&db, "all-fates", &["All-Fates Scroll"]);
    check(&db, r#""all fates""#, &["All-Fates Scroll"]);
    check(&db, "fatesscroll", &["All-Fates Scroll"]);
    check(&db, r#"!allfatesscroll"#, &["All-Fates Scroll"]);
    check(&db, "100000", &["Borrowing 100,000 Arrows"]);
    check(&db, "100,000", &["Borrowing 100,000 Arrows"]);
    // Words with no letters or digits are skipped.
    check(&db, "all // fates", &["All-Fates Scroll"]);
    // Word order still matters inside one term.
    check(&db, "scrollfates", &[]);
}

#[test]
fn has_more_flag() {
    let db = catalog();
    let all = search(&db, "c:c", &SearchOptions::default()).unwrap();
    let n = all.cards.len();
    assert!(n >= 2 && !all.has_more, "{all:?}");
    let opts = |limit| SearchOptions {
        limit,
        all_prints: false,
        ..Default::default()
    };
    let exact = search(&db, "c:c", &opts(n)).unwrap();
    assert_eq!((exact.cards.len(), exact.has_more), (n, false));
    let short = search(&db, "c:c", &opts(n - 1)).unwrap();
    assert_eq!((short.cards.len(), short.has_more), (n - 1, true));
    assert_eq!(short.cards[..], all.cards[..n - 1]);
    let none = search(&db, "c:c", &opts(0)).unwrap();
    assert_eq!(none, SearchResults::default());
}

#[test]
fn summary_has_set_date_and_prices() {
    let db = db::open_in_memory().unwrap();
    insert(
        &db,
        &Card {
            id: "bolt",
            name: "Lightning Bolt",
            set: "m10",
            released: "2009-07-17",
            usd: Some(1.5),
            eur: Some(1.25),
            ..Card::default()
        },
    );
    let r = search(&db, "bolt", &SearchOptions::default()).unwrap();
    let c = &r.cards[0];
    assert_eq!(c.set_name, "M10");
    assert_eq!(c.released_at, "2009-07-17");
    assert_eq!(
        c.prices,
        crate::model::Prices {
            usd: Some(1.5),
            usd_foil: None,
            eur: Some(1.25),
            eur_foil: None,
            tix: None,
        }
    );
}

// ---------------------------------------------------------------------------
// Full syntax: a second, smaller catalog using the V3 columns.
// ---------------------------------------------------------------------------

fn card(id: &'static str, name: &'static str, type_line: &'static str) -> Card {
    Card {
        id,
        name,
        type_line,
        ..Default::default()
    }
}

fn full_catalog() -> rusqlite::Connection {
    let conn = db::open_in_memory().unwrap();
    let cards = vec![
        Card {
            oracle_id: Some("o-visionary"),
            mana_cost: Some("{2}{G}"),
            cmc: 3.0,
            oracle_text: Some("When this creature enters, draw a card.\n{T}: Add {G}."),
            power: Some("2"),
            toughness: Some("2"),
            colors: G,
            identity: G,
            usd: Some(0.5),
            released: "2017-01-01",
            set: "dom",
            extra: vec![
                ("produced_mana", n(G.into())),
                ("illustration_id", t("ill-vis")),
            ],
            ..card("visionary", "Llanowar Visionary", "Creature — Elf Druid")
        },
        // A reprint with the same art, plus a showcase printing.
        Card {
            oracle_id: Some("o-visionary"),
            mana_cost: Some("{2}{G}"),
            cmc: 3.0,
            oracle_text: Some("When this creature enters, draw a card.\n{T}: Add {G}."),
            power: Some("2"),
            toughness: Some("2"),
            colors: G,
            identity: G,
            usd: Some(0.1),
            released: "2023-01-01",
            set: "j25",
            extra: vec![
                ("produced_mana", n(G.into())),
                ("illustration_id", t("ill-vis")),
                ("reprint", n(1)),
            ],
            ..card("visionary-2", "Llanowar Visionary", "Creature — Elf Druid")
        },
        Card {
            oracle_id: Some("o-visionary"),
            mana_cost: Some("{2}{G}"),
            cmc: 3.0,
            oracle_text: Some("When this creature enters, draw a card.\n{T}: Add {G}."),
            power: Some("2"),
            toughness: Some("2"),
            colors: G,
            identity: G,
            usd: Some(3.0),
            released: "2024-01-01",
            set: "j25",
            cn: "400",
            extra: vec![
                ("produced_mana", n(G.into())),
                ("illustration_id", t("ill-vis-2")),
                ("frame_effects", t(r#"["showcase"]"#)),
                ("reprint", n(1)),
            ],
            ..card("visionary-3", "Llanowar Visionary", "Creature — Elf Druid")
        },
        Card {
            mana_cost: Some("{2}{R}{R}"),
            cmc: 4.0,
            oracle_text: Some(
                "Flying (This creature can't be blocked except by creatures with flying or reach.)\nWhenever Alesha attacks, Alesha deals 1 damage.",
            ),
            power: Some("4"),
            toughness: Some("3"),
            colors: R,
            identity: R,
            keywords: r#"["Flying"]"#,
            rarity: "mythic",
            extra: vec![
                ("flavor_text", t("Fire and blood.")),
                ("watermark", t("Mirran")),
            ],
            ..card(
                "alesha",
                "Alesha, Sky Terror",
                "Legendary Creature — Human Warrior",
            )
        },
        Card {
            mana_cost: Some("{1}{W}{W}"),
            cmc: 3.0,
            oracle_text: Some("Flying, protection from red\nVigilance"),
            power: Some("3"),
            toughness: Some("3"),
            colors: W,
            identity: W,
            keywords: r#"["Flying","Protection","Vigilance"]"#,
            ..card("angel", "Stern Angel", "Creature — Angel")
        },
        Card {
            mana_cost: Some("{1}{G}"),
            cmc: 2.0,
            oracle_text: Some("Rampage 2 (Whenever this creature becomes blocked, it gets +2/+2.)"),
            power: Some("2"),
            toughness: Some("2"),
            colors: G,
            identity: G,
            keywords: r#"["Rampage"]"#,
            ..card("bear", "Rampaging Bear", "Creature — Bear")
        },
        Card {
            mana_cost: Some("{1}{W/U}{W/U}"),
            cmc: 3.0,
            oracle_text: Some("Choose one —\n• Draw a card.\n• Gain 3 life."),
            colors: W | U,
            identity: W | U,
            ..card("charm", "Hybrid Charm", "Instant")
        },
        Card {
            mana_cost: Some("{3}{G/P}"),
            cmc: 4.0,
            oracle_text: Some("{1}{U/P}: Draw a card."),
            colors: G,
            identity: G | U,
            ..card("pod", "Phyrexian Pod", "Artifact")
        },
        Card {
            mana_cost: Some(""),
            oracle_text: Some("({T}: Add {W} or {U}.)\nThis land enters tapped."),
            identity: W | U,
            extra: vec![("produced_mana", n((W | U).into()))],
            ..card("tundra", "Tundra", "Land — Plains Island")
        },
        Card {
            oracle_text: Some(
                "{1}: This land becomes a 2/2 Elemental creature until end of turn. It's still a land.",
            ),
            extra: vec![("produced_mana", n(i64::from(crate::model::color::C)))],
            ..card("manland", "Mutating Mesa", "Land")
        },
        Card {
            mana_cost: Some("{3}"),
            cmc: 3.0,
            oracle_text: Some("Crew 1"),
            power: Some("5"),
            toughness: Some("5"),
            ..card("ship", "The Flagship", "Legendary Artifact — Vehicle")
        },
        Card {
            mana_cost: Some("{1}{R}"),
            cmc: 2.0,
            oracle_text: Some("Partner"),
            power: Some("2"),
            toughness: Some("1"),
            colors: R,
            identity: R,
            keywords: r#"["Partner"]"#,
            ..card("partner", "Pia, Partner", "Legendary Creature — Human")
        },
        // Extras and funny cards.
        Card {
            oracle_text: Some("Whenever you roll the planar die, draw."),
            layout: "planar",
            ..card("plane", "Agyrem", "Plane — Ravnica")
        },
        Card {
            mana_cost: Some("{4}"),
            cmc: 4.0,
            extra: vec![("set_type", t("memorabilia"))],
            set: "pcel",
            ..card("chicken", "Robot Chicken", "Artifact Creature — Chicken")
        },
        Card {
            mana_cost: Some("{G}"),
            cmc: 1.0,
            colors: G,
            legal: &[],
            set: "ugl",
            extra: vec![("set_type", t("funny")), ("border_color", t("silver"))],
            ..card("egg", "Chicken Egg", "Creature — Egg")
        },
        Card {
            mana_cost: Some("{B}"),
            cmc: 1.0,
            colors: B,
            legal: &[],
            set: "unk",
            extra: vec![
                ("set_type", t("funny")),
                ("promo_types", t(r#"["playtest"]"#)),
            ],
            ..card("bin", "Bin Chicken", "Creature — Bird")
        },
        // A French printing that only an all_cards import has.
        Card {
            oracle_id: Some("o-visionary"),
            lang: "fr",
            mana_cost: Some("{2}{G}"),
            cmc: 3.0,
            colors: G,
            set: "dom",
            extra: vec![("is_default", n(0))],
            ..card("visionary-fr", "Llanowar Visionary", "Creature — Elf Druid")
        },
    ];
    for c in cards {
        insert(&conn, &c);
    }
    conn.execute_batch(
        "INSERT INTO sets (code, name, set_type, released_at, block_code, parent_set_code) VALUES
            ('dom', 'Dominaria', 'expansion', '2017-01-01', NULL, NULL),
            ('j25', 'Jumpstart', 'draft_innovation', '2023-01-01', NULL, 'dom'),
            ('tst', 'Test', 'expansion', '2020-01-01', 'blk', NULL),
            ('tst2', 'Test 2', 'expansion', '2021-01-01', 'blk', NULL);
         INSERT INTO oracle_stats (oracle_id, prints, paper_prints, sets, paper_sets, illustrations)
         SELECT coalesce(oracle_id, id), count(*), count(*), count(DISTINCT set_code),
                count(DISTINCT set_code), count(DISTINCT illustration_id)
         FROM cards WHERE is_default = 1 GROUP BY coalesce(oracle_id, id);",
    )
    .unwrap();
    conn
}

const VISIONARY: &str = "Llanowar Visionary";

#[test]
fn oracle_text_without_reminder_and_self_references() {
    let db = full_catalog();
    // o: ignores reminder text, fo: doesn't.
    check(&db, "o:blocked", &[]);
    check(&db, "fo:blocked", &["Alesha, Sky Terror", "Rampaging Bear"]);
    check(&db, r#"o:"when ~ enters""#, &[VISIONARY]);
    check(
        &db,
        r#"o:"whenever ~ attacks, ~ deals""#,
        &["Alesha, Sky Terror"],
    );
    check(&db, r#"o:"~ enters tapped""#, &["Tundra"]);
    check(&db, r#"fo:"~ enters tapped""#, &["Tundra"]);
    check(&db, "ft:blood", &["Alesha, Sky Terror"]);
    check(&db, "wm:mirran", &["Alesha, Sky Terror"]);
}

#[test]
fn regexes() {
    let db = full_catalog();
    check(&db, r"o:/^{T}: add/", &[VISIONARY]);
    check(&db, r"o:/^when ~ enters/", &[VISIONARY]);
    check(&db, r"name:/^stern/", &["Stern Angel"]);
    check(
        &db,
        r"t:/^legendary.*human/",
        &["Alesha, Sky Terror", "Pia, Partner"],
    );
    check(&db, r"t:/human$/", &["Pia, Partner"]);
    check(&db, r"-o:/./ t:creature", &["Chicken Egg"]);
}

#[test]
fn mana_costs_devotion_and_produces() {
    let db = full_catalog();
    check(&db, "m:{W/U}{W/U}", &["Hybrid Charm"]);
    check(&db, "m:W t:creature", &["Stern Angel"]);
    check(&db, "m>=2G", &[VISIONARY]);
    check(&db, "m=2G", &[VISIONARY]);
    check(
        &db,
        "m<3G t:creature",
        &["Chicken Egg", VISIONARY, "Rampaging Bear"],
    );
    check(
        &db,
        "devotion:{g}",
        &["Chicken Egg", VISIONARY, "Phyrexian Pod", "Rampaging Bear"],
    );
    check(&db, "devotion>={w}{w}", &["Stern Angel"]);
    check(&db, "devotion={g}{g}", &[]);
    check(&db, "produces=wu", &["Tundra"]);
    check(&db, "produces:w", &["Tundra"]);
    check(&db, "produces:c", &["Mutating Mesa"]);
    check(&db, "is:hybrid", &["Hybrid Charm"]);
    check(&db, "is:phyrexian", &["Phyrexian Pod"]);
}

#[test]
fn numbers_counts_and_comparisons() {
    let db = full_catalog();
    check(&db, "pow>tou", &["Alesha, Sky Terror", "Pia, Partner"]);
    check(&db, "pt>=10", &["The Flagship"]);
    check(
        &db,
        "mv:even t:creature",
        &["Alesha, Sky Terror", "Rampaging Bear", "Pia, Partner"],
    );
    check(&db, "c=2", &["Hybrid Charm"]);
    check(&db, "prints>=3", &[VISIONARY]);
    check(&db, "illustrations=2", &[VISIONARY]);
    check(&db, "sets=2", &[VISIONARY]);
    check(
        &db,
        "is:unique t:legendary",
        &["Alesha, Sky Terror", "Pia, Partner", "The Flagship"],
    );
}

#[test]
fn flags() {
    let db = full_catalog();
    check(&db, "is:bear", &["Rampaging Bear"]);
    check(&db, "is:frenchvanilla", &["Pia, Partner", "Stern Angel"]);
    check(&db, "is:modal", &["Hybrid Charm"]);
    check(&db, "is:manland", &["Mutating Mesa"]);
    check(
        &db,
        "is:commander",
        &["Alesha, Sky Terror", "The Flagship", "Pia, Partner"],
    );
    check(&db, "is:partner", &["Pia, Partner"]);
    check(
        &db,
        "is:spell t:artifact",
        &["Phyrexian Pod", "The Flagship"],
    );
    check(
        &db,
        "is:permanent -t:creature -t:land",
        &["Phyrexian Pod", "The Flagship"],
    );
    check(
        &db,
        "is:historic",
        &[
            "Alesha, Sky Terror",
            "Phyrexian Pod",
            "The Flagship",
            "Pia, Partner",
        ],
    );
    check(&db, "is:party", &["Alesha, Sky Terror"]);
    check(&db, "is:dual", &["Tundra"]);
    check(&db, "is:showcase", &[VISIONARY]);
    check(&db, "is:atypical", &[VISIONARY]);
    check(&db, "not:reprint e:j25", &[]);
}

#[test]
fn default_visibility() {
    let db = full_catalog();
    // Planes only with their type or a set term.
    check(&db, "agyrem", &[]);
    check(&db, "agyrem t:plane", &["Agyrem"]);
    check(&db, "agyrem t:planeswalker", &[]);
    check(&db, "agyrem include:extras", &["Agyrem"]);
    // Memorabilia: revealed by any set term, even negated.
    check(&db, "chicken", &["Chicken Egg"]);
    check(&db, "robot -e:lea", &["Robot Chicken"]);
    // Playtest cards only with is:funny.
    check(&db, "is:funny", &["Chicken Egg", "Bin Chicken"]);
    check(&db, "bin chicken", &[]);
    // Other languages only with lang:.
    let ids = |q: &str| -> Vec<String> {
        let opts = SearchOptions {
            limit: 100,
            all_prints: true,
            ..Default::default()
        };
        let mut v: Vec<String> = search(&db, q, &opts)
            .unwrap()
            .cards
            .into_iter()
            .map(|c| c.id)
            .collect();
        v.sort();
        v
    };
    assert_eq!(ids("visionary e:dom"), ["visionary"]);
    assert_eq!(ids("visionary lang:fr"), ["visionary-fr"]);
    assert_eq!(
        ids("visionary e:dom lang:any"),
        ["visionary", "visionary-fr"]
    );
}

#[test]
fn unique_prefer_order_and_display() {
    let db = full_catalog();
    let ids = |q: &str| -> Vec<String> {
        search(&db, q, &SearchOptions::default())
            .unwrap()
            .cards
            .into_iter()
            .map(|c| c.id)
            .collect()
    };
    // Default: the newest typical printing (not the showcase one).
    assert_eq!(ids("visionary"), ["visionary-2"]);
    assert_eq!(ids("visionary prefer:oldest"), ["visionary"]);
    assert_eq!(ids("visionary prefer:newest"), ["visionary-3"]);
    assert_eq!(ids("visionary prefer:usd-high"), ["visionary-3"]);
    assert_eq!(ids("visionary cheapest:usd"), ["visionary-2"]);
    assert_eq!(ids("visionary prefer:atypical"), ["visionary-3"]);
    assert_eq!(
        ids("visionary unique:prints"),
        ["visionary-2", "visionary", "visionary-3"]
    );
    assert_eq!(ids("visionary ++").len(), 3);
    assert_eq!(ids("visionary unique:art"), ["visionary-2", "visionary-3"]);
    assert_eq!(
        ids("visionary unique:prints order:usd"),
        ["visionary-3", "visionary", "visionary-2"]
    );
    assert_eq!(
        ids("visionary unique:prints order:usd direction:asc"),
        ["visionary-2", "visionary", "visionary-3"]
    );
    assert_eq!(
        ids("visionary unique:prints order:released"),
        ["visionary-3", "visionary-2", "visionary"]
    );
    // Order keys: missing values last, ties by name.
    let names = |q: &str| names_with(&db, q, &SearchOptions::default());
    assert_eq!(
        names("t:creature order:cmc"),
        [
            "Chicken Egg",
            "Pia, Partner",
            "Rampaging Bear",
            VISIONARY,
            "Stern Angel",
            "Alesha, Sky Terror"
        ]
    );
    assert_eq!(names("t:legendary order:power")[0], "Pia, Partner");
    assert_eq!(
        names("t:legendary order:power direction:desc")[0],
        "The Flagship"
    );
    assert_eq!(names("t:creature order:rarity")[0], "Alesha, Sky Terror");
    let r = search(&db, "visionary display:text", &SearchOptions::default()).unwrap();
    assert_eq!(r.display, Some(ast::DisplayMode::Text));
    // all_prints is overridden by an explicit unique:.
    let opts = SearchOptions {
        limit: 100,
        all_prints: true,
        ..Default::default()
    };
    assert_eq!(search(&db, "visionary", &opts).unwrap().cards.len(), 3);
    assert_eq!(
        search(&db, "visionary unique:cards", &opts)
            .unwrap()
            .cards
            .len(),
        1
    );
}

#[test]
fn sets_blocks_groups_dates_and_in() {
    let db = full_catalog();
    check(
        &db,
        "b:tst2 t:legendary",
        &["Alesha, Sky Terror", "Pia, Partner", "The Flagship"],
    );
    check(&db, "g:j25", &[VISIONARY]);
    check(&db, "date>dom t:elf", &[VISIONARY]);
    check(&db, "date>=2024-01-01", &[VISIONARY]);
    check(&db, "in:j25 e:dom", &[VISIONARY]);
    check(&db, "in:fr", &[VISIONARY]);
    check(&db, "st:expansion e:j25", &[VISIONARY]);
    check(&db, "st:draft_innovation", &[]);
    check(&db, "year>=2023 -is:reprint", &[]);
}

/// Result counts and names for parity checks against Scryfall. Reads one
/// query per line from `PARITY_QUERIES` (a file), prints
/// `query\tcount\tid|set|cn|name;…` (all results, in order) per line.
/// `cargo test --release -p scrollrack-core parity_dump -- --ignored --nocapture`
#[test]
#[ignore]
fn parity_dump() {
    let Ok(db) = std::env::var("SCROLLRACK_DB") else {
        return;
    };
    let conn = db::open_read_only(&db).unwrap();
    let file = std::env::var("PARITY_QUERIES").unwrap();
    let out = std::env::var("PARITY_OUT").unwrap();
    let mut lines = Vec::new();
    for q in std::fs::read_to_string(file).unwrap().lines() {
        if q.trim().is_empty() {
            continue;
        }
        let opts = SearchOptions {
            limit: 200_000,
            all_prints: false,
            ..Default::default()
        };
        let t = std::time::Instant::now();
        let line = match search(&conn, q, &opts) {
            Ok(r) => {
                let cards: Vec<String> = r
                    .cards
                    .iter()
                    .map(|c| {
                        format!(
                            "{}|{}|{}|{}",
                            c.oracle_id.clone().unwrap_or_default(),
                            c.set_code,
                            c.collector_number,
                            c.name
                        )
                    })
                    .collect();
                format!(
                    "{q}\t{}\t{:.1}\t{}",
                    r.cards.len(),
                    t.elapsed().as_secs_f64() * 1000.0,
                    cards.join(";;")
                )
            }
            Err(e) => format!("{q}\tERR\t0\t{e}"),
        };
        lines.push(line);
    }
    std::fs::write(out, lines.join("\n")).unwrap();
}

#[test]
fn in_booster() {
    let db = db::open_in_memory().unwrap();
    let mut boosted = card("relic", "Booster Relic", "Legendary Artifact");
    boosted.oracle_id = Some("o-relic");
    boosted.extra = vec![("booster", n(1))];
    let mut reprint = card("relic-promo", "Booster Relic", "Legendary Artifact");
    reprint.oracle_id = Some("o-relic");
    reprint.set = "prm";
    let mut never = card("gift", "Gift Box Relic", "Legendary Artifact");
    never.oracle_id = Some("o-gift");
    for c in [boosted, reprint, never] {
        insert(&db, &c);
    }
    check(&db, "in:booster", &["Booster Relic"]);
    check(&db, "t:legendary -in:booster", &["Gift Box Relic"]);
    check(&db, "is:booster", &["Booster Relic"]);
    // `in:` looks across printings: the promo matches through its sibling.
    let ids: Vec<String> = search(
        &db,
        "in:booster -is:booster",
        &SearchOptions {
            limit: 10,
            all_prints: true,
            ..Default::default()
        },
    )
    .unwrap()
    .cards
    .into_iter()
    .map(|c| c.id)
    .collect();
    assert_eq!(ids, ["relic-promo"]);
}
