use super::ast::*;
use super::*;
use crate::db;
use crate::model::color::{B, G, R, U, W};
use crate::model::{format, text};

fn f(filter: Filter) -> Expr {
    Expr::Filter(filter)
}

fn name(s: &str) -> Expr {
    f(Filter::Name(s.into()))
}

fn not(e: Expr) -> Expr {
    Expr::Not(Box::new(e))
}

fn err(q: &str) -> ParseError {
    match parse(q) {
        Err(e) => e,
        Ok(e) => panic!("{q:?} parsed as {e:?}"),
    }
}

mod parse_tests {
    use super::*;

    #[test]
    fn implicit_and_binds_tighter_than_or() {
        assert_eq!(
            parse("a b or c").unwrap(),
            Expr::Or(vec![Expr::And(vec![name("a"), name("b")]), name("c")])
        );
        assert_eq!(
            parse("a OR b c").unwrap(),
            Expr::Or(vec![name("a"), Expr::And(vec![name("b"), name("c")])])
        );
        assert_eq!(
            parse("a or b or c").unwrap(),
            Expr::Or(vec![name("a"), name("b"), name("c")])
        );
        assert_eq!(
            parse("a and b").unwrap(),
            Expr::And(vec![name("a"), name("b")])
        );
    }

    #[test]
    fn parentheses_override_precedence() {
        assert_eq!(
            parse("a (b or c)").unwrap(),
            Expr::And(vec![name("a"), Expr::Or(vec![name("b"), name("c")])])
        );
        assert_eq!(parse("((a))").unwrap(), name("a"));
    }

    #[test]
    fn negation() {
        assert_eq!(parse("-a").unwrap(), not(name("a")));
        assert_eq!(parse("--a").unwrap(), not(not(name("a"))));
        assert_eq!(
            parse("-(a or b) c").unwrap(),
            Expr::And(vec![not(Expr::Or(vec![name("a"), name("b")])), name("c")])
        );
        assert_eq!(
            parse("-t:elf").unwrap(),
            not(f(Filter::Text {
                field: TextField::Type,
                value: "elf".into()
            }))
        );
        // `not:` is negated `is:`.
        assert_eq!(parse("not:dfc").unwrap(), not(f(Filter::Is(IsFlag::Dfc))));
        // A dash inside a word is not negation.
        assert_eq!(parse("half-elf").unwrap(), name("half-elf"));
    }

    #[test]
    fn quoting_and_exact_names() {
        assert_eq!(
            parse(r#""lightning bolt""#).unwrap(),
            name("lightning bolt")
        );
        assert_eq!(
            parse(r#"!"Fire // Ice""#).unwrap(),
            f(Filter::ExactName("fire // ice".into()))
        );
        assert_eq!(
            parse("!fire ice").unwrap(),
            Expr::And(vec![f(Filter::ExactName("fire".into())), name("ice")])
        );
        assert_eq!(
            parse(r#"o:"draw a card""#).unwrap(),
            f(Filter::Text {
                field: TextField::Oracle,
                value: "draw a card".into()
            })
        );
        // Quoted `or` is a word.
        assert_eq!(
            parse(r#"a "or" b"#).unwrap(),
            Expr::And(vec![name("a"), name("or"), name("b")])
        );
    }

    #[test]
    fn keys_and_values_are_case_insensitive() {
        assert_eq!(
            parse("T:Elf").unwrap(),
            f(Filter::Text {
                field: TextField::Type,
                value: "Elf".into()
            })
        );
        assert_eq!(
            parse("C:WU").unwrap(),
            f(Filter::Color {
                field: ColorField::Colors,
                op: Op::Colon,
                value: ColorValue::Mask(W | U)
            })
        );
        assert_eq!(parse("S:LEA").unwrap(), f(Filter::Set("lea".into())));
        assert_eq!(
            parse("R:Mythic").unwrap(),
            f(Filter::Rarity {
                op: Op::Colon,
                value: Rarity::Mythic
            })
        );
        assert_eq!(
            parse("F:EDH").unwrap(),
            f(Filter::Format {
                legality: Legality::Legal,
                format: format::bit("commander").unwrap()
            })
        );
        assert_eq!(parse("IS:DFC").unwrap(), f(Filter::Is(IsFlag::Dfc)));
    }

    #[test]
    fn names_are_folded() {
        assert_eq!(parse("ÆTHER").unwrap(), name("aether"));
        assert_eq!(parse(r#""Lim-Dûl's""#).unwrap(), name("lim-dul's"));
        assert_eq!(parse("name:Jötun").unwrap(), name("jotun"));
        assert_eq!(
            parse("!Æther").unwrap(),
            f(Filter::ExactName("aether".into()))
        );
        // A lone combining mark folds to nothing.
        assert_eq!(err("\u{301}").offset, 0);
        assert_eq!(err("!\u{301}").offset, 0);
    }

    #[test]
    fn formats_come_from_the_model() {
        for (i, key) in format::ALL.iter().enumerate() {
            assert_eq!(
                parse(&format!("banned:{key}")).unwrap(),
                f(Filter::Format {
                    legality: Legality::Banned,
                    format: 1 << i
                }),
            );
        }
        assert_eq!(
            parse("restricted:PDH").unwrap(),
            f(Filter::Format {
                legality: Legality::Restricted,
                format: format::bit("paupercommander").unwrap()
            })
        );
        let e = err("t:elf legal:vintge");
        assert_eq!((e.offset, e.len), (12, 6), "{e}");
        assert!(e.message.contains("vintge"), "{e}");
    }

    #[test]
    fn comparators() {
        let num = |field, op, value| f(Filter::Number { field, op, value });
        assert_eq!(parse("cmc>=3").unwrap(), num(NumField::Cmc, Op::Ge, 3.0));
        assert_eq!(parse("mv<2").unwrap(), num(NumField::Cmc, Op::Lt, 2.0));
        assert_eq!(
            parse("pow!=1.5").unwrap(),
            num(NumField::Power, Op::Ne, 1.5)
        );
        assert_eq!(
            parse("tou>-1").unwrap(),
            num(NumField::Toughness, Op::Gt, -1.0)
        );
        assert_eq!(parse("usd<=0.5").unwrap(), num(NumField::Usd, Op::Le, 0.5));
        assert_eq!(parse("loy=3").unwrap(), num(NumField::Loyalty, Op::Eq, 3.0));
        assert_eq!(
            parse("def>=5").unwrap(),
            num(NumField::Defense, Op::Ge, 5.0)
        );
        assert_eq!(
            parse("defense<4").unwrap(),
            num(NumField::Defense, Op::Lt, 4.0)
        );
        assert_eq!(
            parse("year>2019").unwrap(),
            f(Filter::Year {
                op: Op::Gt,
                value: 2019
            })
        );
        assert_eq!(
            parse("r>=r").unwrap(),
            f(Filter::Rarity {
                op: Op::Ge,
                value: Rarity::Rare
            })
        );
        assert_eq!(
            parse("id<=esper").unwrap(),
            f(Filter::Color {
                field: ColorField::Identity,
                op: Op::Le,
                value: ColorValue::Mask(W | U | B)
            })
        );
        assert_eq!(
            parse("c:m").unwrap(),
            f(Filter::Color {
                field: ColorField::Colors,
                op: Op::Colon,
                value: ColorValue::Multicolor
            })
        );
        assert_eq!(
            parse("ci:colorless").unwrap(),
            f(Filter::Color {
                field: ColorField::Identity,
                op: Op::Colon,
                value: ColorValue::Mask(0)
            })
        );
    }

    #[test]
    fn error_offsets() {
        // Missing value: points just past the operator.
        let e = err("t:elf cmc>=");
        assert_eq!((e.offset, e.len), (11, 0), "{e}");
        assert!(e.message.contains("cmc>="), "{e}");

        let e = err("cmc>=x");
        assert_eq!((e.offset, e.len), (5, 1), "{e}");

        let e = err("t:elf c:xyz");
        assert_eq!((e.offset, e.len), (8, 3), "{e}");
        assert!(e.message.contains("xyz"));

        let e = err(r#"bolt "lightning"#);
        assert_eq!((e.offset, e.len), (5, 10), "{e}");
        assert!(e.message.contains("quote"));

        let e = err(r#"o:"draw"#);
        assert_eq!(e.offset, 2, "{e}");

        let e = err("a (b or c");
        assert_eq!((e.offset, e.len), (2, 1), "{e}");
        assert!(e.message.contains("unclosed"));

        let e = err("a b)");
        assert_eq!((e.offset, e.len), (3, 1), "{e}");

        let e = err("t:elf foo:bar");
        assert_eq!((e.offset, e.len), (6, 3), "{e}");
        assert!(e.message.contains("foo"));

        let e = err("is:banana");
        assert_eq!((e.offset, e.len), (3, 6), "{e}");

        let e = err("f:notaformat");
        assert_eq!(e.offset, 2, "{e}");

        let e = err("t>elf");
        assert_eq!((e.offset, e.len), (1, 1), "{e}");

        let e = err("r>special");
        assert_eq!(e.offset, 1, "{e}");

        let e = err("c<m");
        assert_eq!(e.offset, 1, "{e}");

        let e = err("include:everything");
        assert_eq!(e.offset, 8, "{e}");
    }

    #[test]
    fn structural_errors() {
        assert_eq!(err("").offset, 0);
        assert_eq!(err("   ").offset, 0);
        assert_eq!(err("or a").offset, 0);
        assert_eq!(err("a or").offset, 4);
        assert_eq!(err("a or or b").offset, 5);
        assert_eq!(err("a ()").offset, 2);
        assert_eq!(err("a -").offset, 2);
        assert_eq!(err("a - b").offset, 2);
        assert_eq!(err("!").offset, 0);
        assert_eq!(err(r#""""#).offset, 0);
        assert_eq!(err("year:abc").offset, 5);
        assert_eq!(err("cmc:inf").offset, 4);
        assert_eq!(err("cn>12a").offset, 3);
    }

    #[test]
    fn error_offsets_are_bytes() {
        // "Æ" is two bytes.
        let e = err("Æther c:q");
        assert_eq!(e.offset, 9);
    }
}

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
                power, toughness, defense, colors)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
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
                colors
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
    check(
        &db,
        "c:c",
        &["Sol Ring", "Wurmcoil Engine", "Japanese Thing", VIAL],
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
            EMERIA,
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
            EMERIA,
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
    };
    let r = search(&db, "aether or bolt", &opts).unwrap();
    let images: Vec<_> = r
        .iter()
        .map(|c| (c.id.as_str(), c.image_normal.as_deref()))
        .collect();
    assert_eq!(
        images,
        [("bolt", Some("https://img/bolt.jpg")), ("vial", None)]
    );
    let r = search(&db, "!aether", &SearchOptions::default()).unwrap();
    assert!(r.is_empty());
    let r = search(&db, r#"!"aether vial""#, &SearchOptions::default()).unwrap();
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
    check(&db, "_", &[]);
    check(&db, "%", &[]);
    check(&db, "!%", &[]);
    check(&db, "!_", &[]);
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
    let r = search(&db, "!\"llanowar elves\"", &SearchOptions::default()).unwrap();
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
    let r = search(&db, "elves s:lea", &SearchOptions::default()).unwrap();
    assert_eq!(
        r.iter().map(|c| c.id.as_str()).collect::<Vec<_>>(),
        ["elves-lea"]
    );
    let r = search(&db, "elves is:digital", &SearchOptions::default()).unwrap();
    assert_eq!(
        r.iter().map(|c| c.id.as_str()).collect::<Vec<_>>(),
        ["elves-j21"]
    );
}

#[test]
fn all_prints_ordered_by_name_then_newest() {
    let db = catalog();
    let opts = SearchOptions {
        limit: 100,
        all_prints: true,
    };
    let r = search(&db, "elves or bears", &opts).unwrap();
    assert_eq!(
        r.iter().map(|c| c.id.as_str()).collect::<Vec<_>>(),
        ["bears", "elves-j21", "elves-m19", "elves-lea"]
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
        },
    );
    assert_eq!(two, all[..2]);
    assert!(
        names_with(
            &db,
            "t:creature",
            &SearchOptions {
                limit: 0,
                all_prints: false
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
            .is_empty()
    );
    match search(&db, "t:elf c:xyz", &SearchOptions::default()) {
        Err(Error::Parse(e)) => assert_eq!(e.offset, 8),
        other => panic!("{other:?}"),
    }
}

/// Timings against the real catalog, if imported. Run with
/// `cargo test --release -p mooligan-core real_db_bench -- --ignored --nocapture`.
#[test]
#[ignore]
fn real_db_bench() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data/mooligan.sqlite");
    if !path.exists() {
        eprintln!("no database at {}", path.display());
        return;
    }
    let conn = db::open(&path).unwrap();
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
        };
        let mut times = Vec::new();
        let mut n = 0;
        for _ in 0..5 {
            let t = std::time::Instant::now();
            n = search(&conn, q, &opts).unwrap().len();
            times.push(t.elapsed());
        }
        times.sort();
        eprintln!(
            "{:>8.1?} median {:>8.1?} min  {n:>3} rows  {q}",
            times[2], times[0]
        );
        if std::env::var("BENCH_PLAN").is_ok() {
            let (sql, params) = build_query(&parse(q).unwrap(), &opts);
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
