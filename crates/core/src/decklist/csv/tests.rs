use super::*;
use crate::decklist::parse as parse_list;

/// The only card of a list.
fn one(text: &str) -> ParsedEntry {
    let list = parse(text).expect("a CSV list");
    assert_eq!(list.errors, []);
    let [entry] = list.entries.as_slice() else {
        panic!("{:?}", list.entries);
    };
    entry.clone()
}

fn some(text: &str) -> Option<String> {
    Some(text.to_string())
}

// Lines of real exports, except where it says otherwise.

#[test]
fn moxfield() {
    let header = r#""Count","Tradelist Count","Name","Edition","Condition","Language","Foil","Tags","Last Modified","Collector Number","Alter","Proxy","Purchase Price""#;
    let row = r#""3","1","Aberrant Researcher // Perfected Form","inr","Good (Lightly Played)","German","","","2025-06-26 08:03:34.780000","52","False","False","0.11""#;
    assert_eq!(
        one(&format!("{header}\r\n{row}\r\n")),
        ParsedEntry {
            line: 2,
            quantity: 3,
            name: "Aberrant Researcher // Perfected Form".into(),
            set_code: some("inr"),
            set_name: some("inr"),
            collector_number: some("52"),
            finish: Some(Finish::Nonfoil),
            condition: Some(Condition::LightlyPlayed),
            lang: some("de"),
            ..ParsedEntry::default()
        }
    );
    let proxy = row.replace("\"False\",\"0.11\"", "\"True\",\"\"");
    let list = parse(&format!("{header}\n{proxy}")).unwrap();
    assert_eq!(list.entries, []);
    assert_eq!(list.errors[0].message, "a proxy");
    assert_eq!(list.errors[0].text, "Aberrant Researcher // Perfected Form");
}

#[test]
fn categories_or_boards() {
    for (header, cell, board, categories) in [
        (
            "Categories",
            "\"Card draw, Ramp\"",
            Board::Main,
            &["Card draw", "Ramp"][..],
        ),
        ("Category", "Ramp", Board::Main, &["Ramp"]),
        ("Category", "Sideboard", Board::Sideboard, &[]),
        (
            "Category",
            "\"Sideboard,Ramp\"",
            Board::Sideboard,
            &["Ramp"],
        ),
        ("Tags", "", Board::Main, &[]),
        ("Board", "Ramp", Board::Main, &[]),
    ] {
        let card = one(&format!("Name,{header}\nOpt,{cell}\n"));
        assert_eq!(card.board, board, "{header} {cell}");
        assert_eq!(card.categories, categories, "{header} {cell}");
    }
    let both = one("Name,Board,Categories\nOpt,Maybeboard,Draw\n");
    assert_eq!(
        (both.board, both.categories),
        (Board::Maybe, vec!["Draw".into()])
    );
}

const MANABOX: &str = "Binder Name,Binder Type,Name,Set code,Set name,Collector number,Foil,\
Rarity,Quantity,ManaBox ID,Scryfall ID,Purchase price,Misprint,Altered,Condition,Language,\
Purchase price currency";

#[test]
fn manabox() {
    let list = parse(&format!(
        "{MANABOX}\n\
         my list,list,\"Millicent, Restless Revenant\",VOC,Crimson Vow Commander,1,normal,mythic,1,\
         64142,2b86b538-0766-440d-a2cd-f5d5bfcfb010,0.47,false,false,near_mint,de,USD\n\
         Box,binder,\"Chatterfang, Squirrel General\",MH2,Modern Horizons 2,151,etched,mythic,2,\
         59424,1785CF85-1ac0-4246-9b89-1a8221a8e1b2,9.62,false,false,played,zh_CN,USD\n"
    ))
    .unwrap();
    assert_eq!(
        list.entries,
        [ParsedEntry {
            line: 3,
            quantity: 2,
            name: "Chatterfang, Squirrel General".into(),
            set_code: some("mh2"),
            set_name: some("Modern Horizons 2"),
            collector_number: some("151"),
            scryfall_id: some("1785cf85-1ac0-4246-9b89-1a8221a8e1b2"),
            finish: Some(Finish::Etched),
            // Cardmarket's grade, which is two steps above "poor".
            condition: Some(Condition::HeavilyPlayed),
            lang: some("zhs"),
            ..ParsedEntry::default()
        }]
    );
    // Lists aren't cards one has, unless that's all that was exported.
    assert_eq!(list.errors[0].line, 2);
    assert_eq!(list.errors[0].message, "not in a binder");
    let wishlist = format!(
        "{MANABOX}\nWants,list,Opt,DOM,Dominaria,60,normal,common,4,1,,,false,false,near_mint,en,USD"
    );
    assert_eq!(one(&wishlist).quantity, 4);
}

#[test]
fn dragon_shield() {
    let card = one("\"sep=,\"\r\n\
         Folder Name,Quantity,Trade Quantity,Card Name,Set Code,Set Name,Card Number,Condition,\
         Printing,Language,Price Bought,Date Bought,AVG,LOW,TREND\r\n\
         Other,1,0,\"Adeline, Resplendent Cathar\",MID,Innistrad: Midnight Hunt,1,LightPlayed,\
         Foil,German,0.29,2022-01-29,10.09,7.49,10.64\r\n");
    assert_eq!(card.name, "Adeline, Resplendent Cathar");
    assert_eq!((card.line, card.quantity), (3, 1));
    assert_eq!(card.finish, Some(Finish::Foil));
    assert_eq!(card.condition, Some(Condition::ModeratelyPlayed));
}

#[test]
fn tcgplayer_app() {
    let card = one(
        "Quantity,Name,Simple Name,Set,Card Number,Set Code,Printing,Condition,\
         Language,Rarity,Product ID,SKU\n\
         1,Accursed Marauder (Retro Frame),Accursed Marauder,Modern Horizons 3,405,MH3,Normal,\
         Near Mint,English,Common,553206,7958459",
    );
    assert_eq!(card.name, "Accursed Marauder");
    assert_eq!(card.set_code, some("mh3"));
    assert_eq!(card.set_name, some("Modern Horizons 3"));
    assert_eq!(card.condition, Some(Condition::NearMint));
}

#[test]
fn delver_lens() {
    let card = one(
        "Name,Acquired Price,Language,Set Code,TCGPlayer Product ID,Number,Foil,Quantity\n\
         \"Blasphemous Act\",\"$13.94\",\"\",\"CMR\",\"226865\",\"661\",\"Foil\",\"1\"",
    );
    assert_eq!(card.finish, Some(Finish::Foil));
    assert_eq!((card.condition, card.lang), (None, None));
}

/// By the headers they're known to write, without a real export at hand.
#[test]
fn deckbox_archidekt_and_mtgo() {
    let deckbox = "Count,Tradelist Count,Name,Edition,Edition Code,Card Number,Condition,\
                   Language,Foil,Signed\n\
                   0,1,Opt,Dominaria,DOM,60,Near Mint,English,,\n\
                   1,1,Thalia,Dark Ascension,DKA,24,Heavily Played,Japanese,foil,";
    // None are owned of the one that's just on the tradelist.
    let card = one(deckbox);
    assert_eq!(card.set_code, some("dka"));
    assert_eq!(card.set_name, some("Dark Ascension"));
    assert_eq!(card.condition, Some(Condition::HeavilyPlayed));

    let card = one(
        "Quantity,Name,Finish,Condition,Date Added,Language,Edition Name,Edition Code,\
         Scryfall ID,Collector Number\n1,Sol Ring,Foil,LP,2025-01-04,JP,Commander Legends,cmr,,472",
    );
    assert_eq!(card.condition, Some(Condition::LightlyPlayed));
    assert_eq!(card.lang, some("ja"));

    let card = one(
        "Card Name,Quantity,ID #,Rarity,Set,Collector #,Premium,Sideboarded,Annotation\n\
         \"Lightning Bolt\",4,35076,Common,M10,146/249,Yes,Yes,0",
    );
    assert_eq!(card.collector_number, some("146"));
    assert_eq!(card.finish, Some(Finish::Foil));
    assert_eq!(card.board, Board::Sideboard);
}

#[test]
fn a_spreadsheet() {
    // Semicolons, as Excel writes it where commas are for decimals; an edition
    // that isn't a code; a quote and a line break in a cell.
    let list = parse(
        "\u{feff}Qty;Card;Edition;Notes\n2x;Opt;Ice Age;\"a \"\"nice\"\"\none; really\"\n\n;Shock;;\n\
         many;Duress;;\n1;;;\n",
    )
    .unwrap();
    assert_eq!(
        list.entries,
        [ParsedEntry {
            line: 2,
            quantity: 2,
            name: "Opt".into(),
            set_name: some("Ice Age"),
            ..ParsedEntry::default()
        }]
    );
    let errors: Vec<(usize, &str)> = (list.errors.iter())
        .map(|e| (e.line, e.message.as_str()))
        .collect();
    assert_eq!(
        errors,
        [
            (5, "no quantity"),
            (6, "“many” isn't a quantity"),
            (7, "no card name")
        ]
    );
    // Without quantities, one of each; without names, ids.
    assert_eq!(one("name\tset\nOpt\tdom").quantity, 1);
    assert_eq!(one("Scryfall ID,Quantity\nABC,2").name, "abc");
    assert!(
        parse("Name,Quantity\nOpt,10000")
            .unwrap()
            .entries
            .is_empty()
    );
}

#[test]
fn an_unclosed_quote_only_loses_its_line() {
    let read = |text: &str| {
        let list = parse(text).unwrap();
        let names: Vec<(usize, String)> = (list.entries.into_iter())
            .map(|e| (e.line, e.name))
            .collect();
        let errors: Vec<(usize, String, String)> = (list.errors.into_iter())
            .map(|e| (e.line, e.text, e.message))
            .collect();
        (names, errors)
    };
    let error = |line, text: &str| (line, text.to_string(), "a quote isn't closed".to_string());
    assert_eq!(
        read("Quantity,Name,Notes\n1,Opt,\n2,Shock,\"old\r\n3,Duress,\n4,\"Bolt, or so\n"),
        (
            vec![(2, "Opt".into()), (4, "Duress".into())],
            vec![error(3, "Shock"), error(5, "Bolt, or so")]
        )
    );
    // The last line, without a line break, and the header.
    assert_eq!(
        read("Quantity,Name\n1,Opt\n1,\"Shock"),
        (vec![(2, "Opt".into())], vec![error(3, "Shock")])
    );
    assert_eq!(
        read("Quantity,Name,\"Notes\n1,Opt,\n").0,
        [(2, "Opt".into())]
    );
}

#[test]
fn delimiters_in_quotes_dont_count() {
    let card = one("Name;\"Notes, \"\"mine\"\", or not, really\";Quantity\nOpt;a, b;2");
    assert_eq!((card.name.as_str(), card.quantity), ("Opt", 2));
}

#[test]
fn card_lists_are_not_csv() {
    for text in [
        "",
        "4 Lightning Bolt\n1 Krenko, Mob Boss",
        "Krenko, Mob Boss\nOpt",
        "Name\nOpt",
        "Deck\n1 Opt",
        "\"unclosed\n1 Opt",
        "4,Lightning Bolt,M10",
        "Quantity,Set\n1,M10",
    ] {
        assert_eq!(parse(text), None, "{text}");
    }
    // Neither the header nor the cards of a list are taken for the other.
    assert_eq!(
        parse_list("About\nName Set, Quantity\n\n1 Opt")
            .entries
            .len(),
        1
    );
}

#[test]
fn finishes_and_conditions() {
    let f = |cell| finish(Some(cell));
    for plain in [
        "Normal", "Nonfoil", "Non-foil", "false", "0", "Regular", "no",
    ] {
        assert_eq!(f(plain), Finish::Nonfoil, "{plain}");
    }
    for foil in ["foil", "FOIL", "True", "1", "Cold Foil", "yes"] {
        assert_eq!(f(foil), Finish::Foil, "{foil}");
    }
    assert_eq!(f("Etched Foil"), Finish::Etched);
    for c in Condition::ALL {
        assert_eq!(condition(c.label(), false), Some(c));
        assert_eq!(condition(c.as_str(), true), Some(c));
    }
    assert_eq!(
        condition("Near Mint Foil", false),
        Some(Condition::NearMint)
    );
    assert_eq!(condition("?", false), None);
}
