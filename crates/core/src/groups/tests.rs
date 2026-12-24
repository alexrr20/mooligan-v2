use rusqlite::Connection;

use super::*;
use crate::collection::{ImportMode, Sort};
use crate::decks::tests::catalog;
use crate::model::{Condition, Finish};

fn foil(card: &str) -> Slot {
    Slot {
        finish: Finish::Foil,
        ..Slot::new(card)
    }
}

fn entries(conn: &Connection, group: &Group) -> Vec<CollectionEntry> {
    cards(conn, &group.id, &ListOptions::default())
        .unwrap()
        .entries
}

/// `(card_id, finish, quantity)` of what's in a group, by name.
fn contents(conn: &Connection, group: &Group) -> Vec<(String, Finish, u32)> {
    entries(conn, group)
        .into_iter()
        .map(|e| (e.card_id, e.finish, e.quantity))
        .collect()
}

fn names(conn: &Connection) -> Vec<(String, u32)> {
    list(conn)
        .unwrap()
        .into_iter()
        .map(|g| (g.group.name, g.copies))
        .collect()
}

#[test]
fn groups_are_made_renamed_and_deleted() {
    let conn = catalog();
    let wish = create(&conn, "Wishlist", Kind::Wanted).unwrap();
    let selling = create(&conn, "  selling ", Kind::Owned).unwrap();
    let binder = create(&conn, "Binder", Kind::Owned).unwrap();
    add(&conn, &wish.id, &Slot::new("cs"), 2).unwrap();
    assert_eq!(selling.name, "selling");
    // Owned ones first, then by name whatever the case.
    let all = names(&conn);
    assert_eq!(
        all.iter()
            .map(|(n, c)| (n.as_str(), *c))
            .collect::<Vec<_>>(),
        [("Binder", 0), ("selling", 0), ("Wishlist", 2)]
    );

    rename(&conn, &selling.id, "Sold soon").unwrap();
    assert_eq!(
        group(&conn, &selling.id).unwrap().unwrap().name,
        "Sold soon"
    );
    assert!(matches!(
        rename(&conn, &binder.id, "  "),
        Err(Error::NoName)
    ));
    assert!(matches!(create(&conn, "", Kind::Owned), Err(Error::NoName)));

    delete(&conn, &wish.id).unwrap();
    assert_eq!(names(&conn).len(), 2);
    assert_eq!(group(&conn, &wish.id).unwrap(), None);
    assert!(entries(&conn, &wish).is_empty());
    for gone in [
        rename(&conn, &wish.id, "x"),
        delete(&conn, &wish.id),
        add(&conn, &wish.id, &Slot::new("cs"), 1).map(drop),
        export_text(&conn, &wish.id, Style::Arena).map(drop),
    ] {
        assert!(matches!(gone, Err(Error::NotFound(_))));
    }
}

#[test]
fn owned_groups_hold_what_there_is() {
    let conn = catalog();
    let binder = create(&conn, "Binder", Kind::Owned).unwrap();
    let selling = create(&conn, "Selling", Kind::Owned).unwrap();
    let bolt = Slot::new("bolt-m10");
    assert!(matches!(
        add(&conn, &binder.id, &bolt, 1),
        Err(Error::NotOwned { owned: 0 })
    ));

    collection::add(&conn, &bolt, 3).unwrap();
    assert_eq!(add(&conn, &binder.id, &bolt, 2).unwrap(), 2);
    assert_eq!(add(&conn, &binder.id, &bolt, 5).unwrap(), 3, "at most all");
    assert!(matches!(
        add(&conn, &binder.id, &bolt, 1),
        Err(Error::NotOwned { owned: 3 })
    ));
    // Foils are another pile, and a card can be in several groups.
    assert!(add(&conn, &binder.id, &foil("bolt-m10"), 1).is_err());
    assert_eq!(add(&conn, &selling.id, &bolt, 1).unwrap(), 1);
    assert_eq!(
        collection::stats(&conn).unwrap().copies,
        3,
        "groups don't change the collection"
    );

    // Copies that leave the collection leave the groups.
    collection::add(&conn, &bolt, -1).unwrap();
    assert_eq!(
        contents(&conn, &binder),
        [("bolt-m10".into(), Finish::Nonfoil, 2)]
    );
    assert_eq!(contents(&conn, &selling)[0].2, 1);
    collection::set_quantity(&conn, &bolt, 0).unwrap();
    assert!(contents(&conn, &binder).is_empty());
    assert!(contents(&conn, &selling).is_empty());
    // And don't come back with new ones.
    collection::add(&conn, &bolt, 3).unwrap();
    assert!(contents(&conn, &binder).is_empty());

    assert_eq!(add(&conn, &binder.id, &bolt, 1).unwrap(), 1, "revived");
    assert_eq!(add(&conn, &binder.id, &bolt, -4).unwrap(), 0);
    assert!(contents(&conn, &binder).is_empty());
}

#[test]
fn a_group_is_made_with_its_cards_or_not_at_all() {
    let conn = catalog();
    let bolt = Slot::new("bolt-m10");
    assert!(matches!(
        create_with(&conn, "Binder", Kind::Owned, &bolt, 1),
        Err(Error::NotOwned { owned: 0 })
    ));
    assert!(create_with_matching(&conn, "Binder", Kind::Owned, None, "nope:").is_err());
    assert_eq!(names(&conn), []);

    collection::add(&conn, &bolt, 3).unwrap();
    create_with(&conn, "Binder", Kind::Owned, &bolt, 2).unwrap();
    let (_, added) = create_with_matching(&conn, "All", Kind::Owned, None, "").unwrap();
    assert_eq!(added.copies, 3);
    assert_eq!(names(&conn), [("All".into(), 3), ("Binder".into(), 2)]);
}

#[test]
fn wishlists_ignore_the_collection() {
    let conn = catalog();
    let wish = create(&conn, "Wishlist", Kind::Wanted).unwrap();
    let bolt = Slot::new("bolt-m10");
    assert_eq!(add(&conn, &wish.id, &bolt, 4).unwrap(), 4);
    assert_eq!(collection::stats(&conn).unwrap().copies, 0);
    collection::add(&conn, &bolt, 1).unwrap();
    collection::set_quantity(&conn, &bolt, 0).unwrap();
    collection::import_text(&conn, "1 Counterspell", ImportMode::Replace).unwrap();
    assert_eq!(
        contents(&conn, &wish),
        [("bolt-m10".into(), Finish::Nonfoil, 4)]
    );
    assert!(matches!(
        add(&conn, &wish.id, &Slot::new("nope"), 1),
        Err(Error::Collection(collection::Error::UnknownCard(_)))
    ));
}

#[test]
fn replacing_the_collection_keeps_what_is_still_there() {
    let conn = catalog();
    let binder = create(&conn, "Binder", Kind::Owned).unwrap();
    for (card, n) in [("bolt-m10", 4), ("cs", 2)] {
        collection::add(&conn, &Slot::new(card), n).unwrap();
        add(&conn, &binder.id, &Slot::new(card), n).unwrap();
    }
    collection::import_text(
        &conn,
        "3 Lightning Bolt (M10) 146\n1 Goblin Guide",
        ImportMode::Replace,
    )
    .unwrap();
    assert_eq!(
        contents(&conn, &binder),
        [("bolt-m10".into(), Finish::Nonfoil, 3)]
    );
}

#[test]
fn an_edited_entry_stays_in_its_binder() {
    let conn = catalog();
    let binder = create(&conn, "Binder", Kind::Owned).unwrap();
    let wish = create(&conn, "Wishlist", Kind::Wanted).unwrap();
    let bolt = Slot::new("bolt-m10");
    collection::add(&conn, &bolt, 3).unwrap();
    collection::add(&conn, &foil("bolt-m10"), 1).unwrap();
    add(&conn, &binder.id, &bolt, 2).unwrap();
    add(&conn, &binder.id, &foil("bolt-m10"), 1).unwrap();
    add(&conn, &wish.id, &bolt, 1).unwrap();
    let entry = collection::entries_for_card(&conn, "o-bolt").unwrap()[0].clone();
    assert_eq!(entry.finish, Finish::Nonfoil);
    // They were foils all along: both piles become one.
    collection::update_entry(&conn, &entry.id, &foil("bolt-m10")).unwrap();
    assert_eq!(
        contents(&conn, &binder),
        [("bolt-m10".into(), Finish::Foil, 3)]
    );
    assert_eq!(
        contents(&conn, &wish),
        [("bolt-m10".into(), Finish::Nonfoil, 1)]
    );
}

#[test]
fn groups_list_total_and_export_like_the_collection() {
    let conn = catalog();
    let wish = create(&conn, "Wishlist", Kind::Wanted).unwrap();
    let other = create(&conn, "Other", Kind::Wanted).unwrap();
    add(&conn, &wish.id, &Slot::new("bolt-m10"), 2).unwrap();
    add(&conn, &wish.id, &Slot::new("cs"), 1).unwrap();
    add(&conn, &wish.id, &Slot::new("guide"), 1).unwrap();
    add(&conn, &other.id, &Slot::new("elf"), 1).unwrap();
    let page = cards(
        &conn,
        &wish.id,
        &ListOptions {
            query: "t:instant".into(),
            sort: Sort::Name,
            limit: 1,
            offset: 1,
            ..ListOptions::default()
        },
    )
    .unwrap();
    assert_eq!(page.total, 2);
    assert_eq!(page.entries[0].card_id, "bolt-m10");
    let s = stats(&conn, &wish.id).unwrap();
    assert_eq!((s.cards, s.copies), (3, 4));
    // 2×2 (Bolt) + 3 (Guide) + 1 (Counterspell).
    assert!((s.value_usd - 8.0).abs() < 1e-9, "{}", s.value_usd);
    let text = export_text(&conn, &wish.id, Style::Arena).unwrap().text;
    assert!(text.contains("2 Lightning Bolt (M10) 146"), "{text}");
    assert!(!text.contains("Elves"), "{text}");
}

#[test]
fn memberships_say_where_each_pile_is() {
    let conn = catalog();
    let binder = create(&conn, "Binder", Kind::Owned).unwrap();
    let wish = create(&conn, "Wishlist", Kind::Wanted).unwrap();
    let gone = create(&conn, "Gone", Kind::Wanted).unwrap();
    collection::add(&conn, &Slot::new("bolt-m10"), 3).unwrap();
    collection::add(&conn, &Slot::new("cs"), 1).unwrap();
    add(&conn, &binder.id, &Slot::new("bolt-m10"), 2).unwrap();
    add(&conn, &wish.id, &Slot::new("bolt-m10"), 1).unwrap();
    add(&conn, &wish.id, &foil("bolt-m10"), 4).unwrap();
    add(&conn, &gone.id, &Slot::new("cs"), 1).unwrap();
    delete(&conn, &gone.id).unwrap();
    let found = memberships(&conn, &["bolt-m10", "cs", "elf"]).unwrap();
    let owned = collection::entries_for_card(&conn, "o-bolt").unwrap();
    assert_eq!(
        found[&owned[0].slot()],
        HashMap::from([(binder.id, 2), (wish.id.clone(), 1)])
    );
    assert_eq!(found.len(), 2, "{found:?}");
    let foils = Slot {
        lang: Some("en".into()),
        ..foil("bolt-m10")
    };
    assert_eq!(found[&foils], HashMap::from([(wish.id, 4)]));
    let counts = collection::quantities(&conn, &["bolt-m10", "elf"]).unwrap();
    assert_eq!(counts, HashMap::from([(owned[0].slot(), 3)]));
}

#[test]
fn a_card_that_left_the_catalog_can_be_taken_out() {
    let conn = catalog();
    let wish = create(&conn, "Wishlist", Kind::Wanted).unwrap();
    add(&conn, &wish.id, &Slot::new("cs"), 2).unwrap();
    let slot = entries(&conn, &wish)[0].slot();
    conn.execute("DELETE FROM cards WHERE id = 'cs'", [])
        .unwrap();
    assert_eq!(add(&conn, &wish.id, &slot, -1).unwrap(), 1);
}

/// `(line, copies added, copies owned)` of the lines there weren't enough copies for.
fn short(report: &ImportReport) -> Vec<(usize, u32, u32)> {
    (report.short.iter())
        .map(|s| (s.line.entry.line, s.added, s.owned))
        .collect()
}

/// Two nonfoil and one foil M10 Bolt, three 2XM ones, and a played Guide.
fn stocked() -> (Connection, Group) {
    let conn = catalog();
    for (slot, copies) in [
        (Slot::new("bolt-m10"), 2),
        (foil("bolt-m10"), 1),
        (Slot::new("bolt-2xm"), 3),
        (
            Slot {
                condition: Condition::HeavilyPlayed,
                ..Slot::new("guide")
            },
            1,
        ),
    ] {
        collection::add(&conn, &slot, copies).unwrap();
    }
    let binder = create(&conn, "Binder", Kind::Owned).unwrap();
    (conn, binder)
}

fn total(conn: &Connection) -> u32 {
    collection::stats(conn).unwrap().copies
}

#[test]
fn a_list_takes_the_collections_copies() {
    let (conn, binder) = stocked();
    // The first line can use any copy, but leaves the others theirs.
    let list = "4 Lightning Bolt\n1 Lightning Bolt (M10) 146 *F*\n1 Lightning Bolt (M10)\n\
                2 Goblin Guide\n1 Counterspell\n1 No Such Card\nwhat";
    let report = import_text(&conn, &binder.id, list, ImportFrom::Collection).unwrap();
    assert_eq!(report.cards_added, 7);
    assert_eq!(short(&report), [(4, 1, 1), (5, 0, 0)]);
    assert_eq!(report.unresolved.len() + report.errors.len(), 2);
    let mut got = contents(&conn, &binder);
    got.sort();
    assert_eq!(
        got,
        [
            ("bolt-2xm".into(), Finish::Nonfoil, 3),
            ("bolt-m10".into(), Finish::Nonfoil, 2),
            ("bolt-m10".into(), Finish::Foil, 1),
            ("guide".into(), Finish::Nonfoil, 1),
        ]
    );
    assert_eq!(total(&conn), 7, "the collection stays as it is");

    // They're all in there now.
    let again = import_text(&conn, &binder.id, "1 Goblin Guide", ImportFrom::Collection).unwrap();
    assert_eq!((again.cards_added, short(&again)), (0, vec![(1, 0, 1)]));
}

#[test]
fn a_list_takes_the_printing_and_finish_it_names() {
    let (conn, binder) = stocked();
    let import = |text| import_text(&conn, &binder.id, text, ImportFrom::Collection).unwrap();
    // Unmarked, nonfoil copies go first, whatever the printing.
    import("4 Lightning Bolt");
    assert_eq!(
        contents(&conn, &binder),
        [
            ("bolt-2xm".into(), Finish::Nonfoil, 3),
            ("bolt-m10".into(), Finish::Nonfoil, 1),
        ]
    );
    let report = import("4 Lightning Bolt (M10) 146\n1 Lightning Bolt (2XM) 129 *F*");
    assert_eq!(report.cards_added, 2);
    assert_eq!(short(&report), [(1, 2, 3), (2, 0, 0)]);

    // An unknown printing is any, and only mentioned if there was one.
    let report = import("1 Goblin Guide (XYZ) 9\n1 Counterspell (XYZ) 9");
    assert_eq!(report.cards_added, 1);
    let inexact: Vec<usize> = report.inexact.iter().map(|e| e.entry.line).collect();
    assert_eq!((inexact, short(&report)), (vec![1], vec![(2, 0, 0)]));
}

#[test]
fn a_list_of_new_cards_goes_in_the_collection_too() {
    let (conn, binder) = stocked();
    add(&conn, &binder.id, &Slot::new("bolt-m10"), 1).unwrap();
    let list = "2 Lightning Bolt (M10) 146\n1 Counterspell *F*\n1 Lightning Bolt (M10) 146";
    let report = import_text(&conn, &binder.id, list, ImportFrom::New).unwrap();
    assert_eq!((report.cards_added, report.short.len()), (4, 0));
    assert_eq!(total(&conn), 11);
    let mut got = contents(&conn, &binder);
    got.sort();
    assert_eq!(
        got,
        [
            ("bolt-m10".into(), Finish::Nonfoil, 4),
            ("cs".into(), Finish::Foil, 1),
        ]
    );
}

#[test]
fn a_list_of_wanted_cards_leaves_the_collection_alone() {
    let (conn, _) = stocked();
    let wish = create(&conn, "Wishlist", Kind::Wanted).unwrap();
    for from in [ImportFrom::Collection, ImportFrom::New] {
        let report = import_text(&conn, &wish.id, "2 Counterspell", from).unwrap();
        assert_eq!((report.cards_added, report.short.len()), (2, 0));
    }
    assert_eq!(contents(&conn, &wish), [("cs".into(), Finish::Nonfoil, 4)]);
    assert_eq!(total(&conn), 7);

    delete(&conn, &wish.id).unwrap();
    let gone = import_text(&conn, &wish.id, "1 Counterspell", ImportFrom::New);
    assert!(matches!(gone, Err(Error::NotFound(_))));
}

#[test]
fn everything_that_matches_is_added_at_once() {
    let (conn, binder) = stocked();
    let wish = create(&conn, "Wishlist", Kind::Wanted).unwrap();
    add(&conn, &binder.id, &Slot::new("bolt-m10"), 1).unwrap();

    let added = |copies, matching, not_owned| Added {
        copies,
        matching,
        not_owned,
    };
    let bolts = |group: &Group, from| add_matching(&conn, &group.id, from, "bolt").unwrap();
    // Whole piles in a binder, one of each on a wishlist.
    assert_eq!(bolts(&binder, None), added(5, 3, 0));
    assert_eq!(bolts(&binder, None), added(0, 3, 0), "they're there");
    assert_eq!(bolts(&wish, None), added(3, 3, 0));
    assert_eq!(list(&conn).unwrap()[0].copies, 6);

    // From a wishlist: the copies there are, or as many as it wants.
    let more = create(&conn, "More", Kind::Wanted).unwrap();
    let got = create(&conn, "Got", Kind::Owned).unwrap();
    add(&conn, &wish.id, &Slot::new("cs"), 4).unwrap();
    add(&conn, &wish.id, &Slot::new("bolt-m10"), 4).unwrap();
    let all = |to: &Group| add_matching(&conn, &to.id, Some(&wish.id), " ").unwrap();
    assert_eq!(all(&more), added(11, 4, 0));
    assert_eq!(all(&got), added(4, 4, 1));
    assert_eq!(all(&wish), added(0, 4, 0), "from itself");

    assert!(matches!(
        add_matching(&conn, &got.id, None, "cmc>>1"),
        Err(Error::Collection(collection::Error::Search(_)))
    ));
}

#[test]
fn a_csv_takes_the_piles_it_names() {
    let conn = catalog();
    let played = Slot {
        condition: Condition::LightlyPlayed,
        ..Slot::new("cs")
    };
    collection::add(&conn, &Slot::new("cs"), 2).unwrap();
    collection::add(&conn, &played, 2).unwrap();
    let binder = create(&conn, "Binder", Kind::Owned).unwrap();
    let csv = "Quantity,Name,Set,Condition,Scryfall ID\n3,Counterspell,mh2,LP,cs\n";
    let report = import_text(&conn, &binder.id, csv, ImportFrom::Collection).unwrap();
    assert_eq!(report.cards_added, 2);
    assert_eq!((report.short[0].added, report.short[0].owned), (2, 2));
    let there = cards(&conn, &binder.id, &ListOptions::default()).unwrap();
    assert_eq!(there.entries.len(), 1);
    assert_eq!(there.entries[0].condition, Condition::LightlyPlayed);

    // A line that says less leaves the copies to those that say more, also
    // when each says something.
    for csv in [
        "Quantity,Name,Foil,Condition\n2,Counterspell,,\n2,Counterspell,,NM\n",
        "Quantity,Name,Condition,Language\n2,Counterspell,LP,\n2,Counterspell,LP,en\n",
    ] {
        let binder = create(&conn, "Another", Kind::Owned).unwrap();
        let report = import_text(&conn, &binder.id, csv, ImportFrom::Collection).unwrap();
        let first = report.short.iter().map(|s| s.line.entry.line).next();
        let expected = if csv.contains("LP") {
            (2, Some(2))
        } else {
            (4, None)
        };
        assert_eq!((report.cards_added, first), expected, "{csv}");
    }
}
