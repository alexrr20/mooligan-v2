//! Laying a deck's cards out: in groups (by type, mana value, …) and in an
//! order. What to show is up to the UI; it gets positions in
//! [`super::DeckList::cards`].

use std::cmp::{Ordering, Reverse};
use std::collections::HashMap;

use super::{DeckCard, categories};
use crate::category;
use crate::model::{Board, Marketplace, color, text};

/// What the main deck is split by. The other boards are never split.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum GroupBy {
    #[default]
    Type,
    /// The user's own ([`super::categories`]). A card with several is in
    /// several groups.
    Category,
    ManaValue,
    Color,
    Rarity,
    Set,
    Nothing,
}

impl GroupBy {
    pub const ALL: [GroupBy; 7] = [
        GroupBy::Type,
        GroupBy::Category,
        GroupBy::ManaValue,
        GroupBy::Color,
        GroupBy::Rarity,
        GroupBy::Set,
        GroupBy::Nothing,
    ];

    /// For settings; **never rename**.
    pub fn as_str(self) -> &'static str {
        match self {
            GroupBy::Type => "type",
            GroupBy::Category => "category",
            GroupBy::ManaValue => "mana_value",
            GroupBy::Color => "color",
            GroupBy::Rarity => "rarity",
            GroupBy::Set => "set",
            GroupBy::Nothing => "nothing",
        }
    }

    pub fn from_key(key: &str) -> Option<GroupBy> {
        GroupBy::ALL.into_iter().find(|g| g.as_str() == key)
    }

    /// Human-readable name ("Mana value").
    pub fn label(self) -> &'static str {
        match self {
            GroupBy::Type => "Type",
            GroupBy::Category => "Category",
            GroupBy::ManaValue => "Mana value",
            GroupBy::Color => "Color",
            GroupBy::Rarity => "Rarity",
            GroupBy::Set => "Set",
            GroupBy::Nothing => "Nothing",
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum SortBy {
    #[default]
    Name,
    ManaValue,
    Color,
    Type,
    Rarity,
    /// Of one copy, in its finish.
    Price,
    Quantity,
}

impl SortBy {
    pub const ALL: [SortBy; 7] = [
        SortBy::Name,
        SortBy::ManaValue,
        SortBy::Color,
        SortBy::Type,
        SortBy::Rarity,
        SortBy::Price,
        SortBy::Quantity,
    ];

    fn as_str(self) -> &'static str {
        match self {
            SortBy::Name => "name",
            SortBy::ManaValue => "mana_value",
            SortBy::Color => "color",
            SortBy::Type => "type",
            SortBy::Rarity => "rarity",
            SortBy::Price => "price",
            SortBy::Quantity => "quantity",
        }
    }

    /// Human-readable name ("Mana value").
    pub fn label(self) -> &'static str {
        match self {
            SortBy::Name => "Name",
            SortBy::ManaValue => "Mana value",
            SortBy::Color => "Color",
            SortBy::Type => "Type",
            SortBy::Rarity => "Rarity",
            SortBy::Price => "Price",
            SortBy::Quantity => "Quantity",
        }
    }

    /// What `card`, at `ix` in the deck, is sorted by. Cards without one go
    /// last either way: those the catalog doesn't have, those without a
    /// price, and lands where they would all come out the same.
    fn key(self, ix: usize, card: &DeckCard, market: Marketplace) -> Option<f64> {
        let summary = card.card.as_ref()?;
        let kind = TypeGroup::of_card(card);
        let spell = kind != TypeGroup::Lands;
        match self {
            // The deck's own order.
            SortBy::Name => Some(ix as f64),
            SortBy::ManaValue => spell.then_some(card.cmc),
            // Colors that aren't told apart by the group are kept together.
            SortBy::Color => spell.then(|| {
                f64::from(ColorGroup::of(card.colors) as u8) * 100. + f64::from(card.colors)
            }),
            SortBy::Type => Some(f64::from(kind as u8)),
            SortBy::Rarity => Some(rarity_rank(&summary.rarity) as f64),
            SortBy::Price => card.unit_price(market),
            SortBy::Quantity => Some(f64::from(card.quantity)),
        }
    }
}

/// The order of the cards in each group. Ties are by name.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Sort {
    pub by: SortBy,
    pub descending: bool,
}

impl Sort {
    /// By `by`, the way round people mostly want it: the priciest, rarest
    /// and most copies first.
    pub fn new(by: SortBy) -> Sort {
        Sort {
            by,
            descending: matches!(by, SortBy::Rarity | SortBy::Price | SortBy::Quantity),
        }
    }

    /// What picking `by` does: sort by it, or turn the order round if that's
    /// what it's sorted by already.
    pub fn pick(self, by: SortBy) -> Sort {
        if self.by == by {
            Sort {
                descending: !self.descending,
                ..self
            }
        } else {
            Sort::new(by)
        }
    }

    /// For settings: the key, after a `-` if descending.
    pub fn to_key(self) -> String {
        let sign = if self.descending { "-" } else { "" };
        format!("{sign}{}", self.by.as_str())
    }

    pub fn from_key(key: &str) -> Option<Sort> {
        let (descending, by) = match key.strip_prefix('-') {
            Some(by) => (true, by),
            None => (false, key),
        };
        let by = SortBy::ALL.into_iter().find(|s| s.as_str() == by)?;
        Some(Sort { by, descending })
    }

    fn compare(self, a: Option<f64>, b: Option<f64>) -> Ordering {
        match (a, b) {
            (Some(a), Some(b)) if self.descending => b.total_cmp(&a),
            (Some(a), Some(b)) => a.total_cmp(&b),
            (a, b) => a.is_none().cmp(&b.is_none()),
        }
    }
}

/// A board's cards.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Section {
    pub board: Board,
    /// Every card once, also if it's in several groups.
    pub copies: u32,
    /// At least one.
    pub groups: Vec<Group>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Group {
    /// What its cards have in common, if the board is split.
    pub key: Option<GroupKey>,
    pub copies: u32,
    /// Positions in the cards given.
    pub cards: Vec<usize>,
}

/// The value the cards of a [`Group`] share, in the order groups come in.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum GroupKey {
    Type(TypeGroup),
    ManaValue(u32),
    Color(ColorGroup),
    /// How rare, and what it's called. The rarest first.
    Rarity(Reverse<usize>, String),
    /// Release date, newest first, name and code.
    Set(Reverse<String>, String, String),
    /// One of the user's own, after its [`category::key`]: in alphabetical
    /// order.
    Category(String, String),
    /// Those without a category yet, but for lands.
    Uncategorized,
    /// Those of a deck split by color or mana value, which say nothing about
    /// its lands, or the ones without a category.
    Lands,
    /// Not in the catalog.
    Unknown,
}

impl GroupKey {
    /// The groups `card` goes in: one, or one for each of its categories. `None`
    /// is the only group of what isn't split.
    fn all_of(
        card: &DeckCard,
        by: GroupBy,
        releases: &Releases,
        spelled: &Spelled,
    ) -> Vec<Option<GroupKey>> {
        if by != GroupBy::Category || card.categories.is_empty() {
            return vec![GroupKey::of(card, by, releases)];
        }
        (card.categories.iter())
            .map(|name| category::key(name))
            .map(|key| {
                let name = spelled.get(&key).cloned().unwrap_or_default();
                Some(GroupKey::Category(key, name))
            })
            .collect()
    }

    fn of(card: &DeckCard, by: GroupBy, releases: &Releases) -> Option<GroupKey> {
        let kind = TypeGroup::of_card(card);
        if by == GroupBy::Nothing {
            return None;
        }
        if by == GroupBy::Type {
            return Some(GroupKey::Type(kind));
        }
        let Some(summary) = &card.card else {
            return Some(GroupKey::Unknown);
        };
        Some(match by {
            GroupBy::ManaValue | GroupBy::Color | GroupBy::Category if kind == TypeGroup::Lands => {
                GroupKey::Lands
            }
            GroupBy::Category => GroupKey::Uncategorized,
            // Half mana, on an Un-card, counts as none.
            GroupBy::ManaValue => GroupKey::ManaValue(card.cmc.max(0.) as u32),
            GroupBy::Color => GroupKey::Color(ColorGroup::of(card.colors)),
            GroupBy::Rarity => GroupKey::Rarity(
                Reverse(rarity_rank(&summary.rarity)),
                summary.rarity.clone(),
            ),
            GroupBy::Set => GroupKey::Set(
                Reverse(releases[summary.set_code.as_str()].to_string()),
                summary.set_name.clone(),
                summary.set_code.clone(),
            ),
            GroupBy::Type | GroupBy::Nothing => return None,
        })
    }

    pub fn label(&self) -> String {
        match self {
            GroupKey::Type(kind) => kind.label().into(),
            GroupKey::ManaValue(n) => format!("Mana value {n}"),
            GroupKey::Color(color) => color.label().into(),
            GroupKey::Rarity(_, name) => text::capitalized(name),
            GroupKey::Set(_, name, _) => name.clone(),
            GroupKey::Category(_, name) => name.clone(),
            GroupKey::Uncategorized => "Uncategorized".into(),
            GroupKey::Lands => TypeGroup::Lands.label().into(),
            GroupKey::Unknown => "Unknown".into(),
        }
    }

    /// The type its cards have, if that's what they share.
    pub fn kind(&self) -> Option<TypeGroup> {
        match self {
            GroupKey::Type(kind) => Some(*kind),
            GroupKey::Lands => Some(TypeGroup::Lands),
            _ => None,
        }
    }

    /// The category its cards have, if that's what they share.
    pub fn category(&self) -> Option<&str> {
        match self {
            GroupKey::Category(_, name) => Some(name),
            _ => None,
        }
    }
}

/// How the deck spells its categories, by [`category::key`].
type Spelled = HashMap<String, String>;

/// When the sets of some cards came out, by set code.
type Releases<'a> = HashMap<&'a str, &'a str>;

/// The date of each set's earliest card here: a set can go on getting cards,
/// so its printings don't all have the same.
fn releases(cards: &[DeckCard]) -> Releases<'_> {
    let mut releases = Releases::new();
    for card in cards.iter().filter_map(|c| c.card.as_ref()) {
        let date = card.released_at.as_str();
        let first = releases.entry(&card.set_code).or_insert(date);
        *first = date.min(*first);
    }
    releases
}

/// The boards that have cards, in [`Board::ALL`] order. `cards` are in
/// [`super::DeckList::cards`] order. By category, a card can be in several
/// groups of its board.
pub fn arrange(
    cards: &[DeckCard],
    group: GroupBy,
    sort: Sort,
    market: Marketplace,
) -> Vec<Section> {
    let releases = releases(cards);
    let spelled: Spelled = (categories::of_deck(cards).into_iter())
        .map(|name| (category::key(&name), name))
        .collect();
    let mut sections = Vec::new();
    for board in Board::ALL {
        let mut order: Vec<(usize, Option<f64>)> = (cards.iter().enumerate())
            .filter(|(_, card)| card.board == board)
            .map(|(ix, card)| (ix, sort.by.key(ix, card, market)))
            .collect();
        // Stable, so ties stay in the deck's order.
        order.sort_by(|(_, a), (_, b)| sort.compare(*a, *b));

        let by = match board {
            Board::Main => group,
            _ => GroupBy::Nothing,
        };
        let mut section = Section {
            board,
            copies: 0,
            groups: Vec::new(),
        };
        for (ix, _) in order {
            let card = &cards[ix];
            section.copies = section.copies.saturating_add(card.quantity);
            for key in GroupKey::all_of(card, by, &releases, &spelled) {
                match section.groups.iter_mut().find(|g| g.key == key) {
                    Some(group) => {
                        group.copies = group.copies.saturating_add(card.quantity);
                        group.cards.push(ix);
                    }
                    None => section.groups.push(Group {
                        key,
                        copies: card.quantity,
                        cards: vec![ix],
                    }),
                }
            }
        }
        section.groups.sort_by(|a, b| a.key.cmp(&b.key));
        if !section.groups.is_empty() {
            sections.push(section);
        }
    }
    sections
}

/// A card's main type, from its type line.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum TypeGroup {
    Creatures,
    Planeswalkers,
    Instants,
    Sorceries,
    Artifacts,
    Enchantments,
    Battles,
    Other,
    Lands,
}

impl TypeGroup {
    pub fn of(type_line: Option<&str>) -> TypeGroup {
        // The front face decides (MDFCs with a land back count as spells).
        let front = type_line
            .unwrap_or("")
            .split("//")
            .next()
            .unwrap_or("")
            .split('—')
            .next()
            .unwrap_or("");
        let has = |t: &str| front.split_whitespace().any(|w| w == t);
        if has("Creature") {
            TypeGroup::Creatures
        } else if has("Land") {
            TypeGroup::Lands
        } else if has("Planeswalker") {
            TypeGroup::Planeswalkers
        } else if has("Instant") {
            TypeGroup::Instants
        } else if has("Sorcery") {
            TypeGroup::Sorceries
        } else if has("Battle") {
            TypeGroup::Battles
        } else if has("Artifact") {
            TypeGroup::Artifacts
        } else if has("Enchantment") {
            TypeGroup::Enchantments
        } else {
            TypeGroup::Other
        }
    }

    pub fn of_card(card: &DeckCard) -> TypeGroup {
        TypeGroup::of(card.card.as_ref().and_then(|c| c.type_line.as_deref()))
    }

    pub fn label(self) -> &'static str {
        match self {
            TypeGroup::Creatures => "Creatures",
            TypeGroup::Planeswalkers => "Planeswalkers",
            TypeGroup::Instants => "Instants",
            TypeGroup::Sorceries => "Sorceries",
            TypeGroup::Artifacts => "Artifacts",
            TypeGroup::Enchantments => "Enchantments",
            TypeGroup::Battles => "Battles",
            TypeGroup::Other => "Other",
            TypeGroup::Lands => "Lands",
        }
    }
}

/// A card's color, if it has only one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum ColorGroup {
    White,
    Blue,
    Black,
    Red,
    Green,
    Multicolor,
    Colorless,
}

impl ColorGroup {
    /// `colors`: a [`crate::model::color`] bitmask.
    pub fn of(colors: u8) -> ColorGroup {
        match colors {
            0 => ColorGroup::Colorless,
            color::W => ColorGroup::White,
            color::U => ColorGroup::Blue,
            color::B => ColorGroup::Black,
            color::R => ColorGroup::Red,
            color::G => ColorGroup::Green,
            _ => ColorGroup::Multicolor,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            ColorGroup::White => "White",
            ColorGroup::Blue => "Blue",
            ColorGroup::Black => "Black",
            ColorGroup::Red => "Red",
            ColorGroup::Green => "Green",
            ColorGroup::Multicolor => "Multicolor",
            ColorGroup::Colorless => "Colorless",
        }
    }
}

/// How rare one of Scryfall's rarities is, `0` for common.
fn rarity_rank(rarity: &str) -> usize {
    const RARITIES: [&str; 6] = ["common", "uncommon", "rare", "mythic", "special", "bonus"];
    (RARITIES.iter())
        .position(|r| *r == rarity)
        .unwrap_or(RARITIES.len())
}

#[cfg(test)]
mod tests {
    use super::super::tests::catalog;
    use super::super::{Slot, add_card, create_deck, deck};
    use super::*;

    /// The test catalog's cards on some boards, as (label, card ids) per
    /// group, `Board` names standing in for what isn't split.
    fn arranged(group: GroupBy, sort: Sort) -> Vec<(String, Vec<String>)> {
        let conn = catalog();
        let d = create_deck(&conn, "All", None).unwrap();
        for (board, id, n) in [
            (Board::Main, "guide", 4),
            (Board::Main, "bolt-m10", 3),
            (Board::Main, "bolt-2xm", 1),
            (Board::Main, "elf", 2),
            (Board::Main, "cs", 2),
            (Board::Main, "mountain", 20),
            (Board::Sideboard, "cs", 1),
            (Board::Sideboard, "elf", 3),
        ] {
            add_card(&conn, &d.id, &Slot::new(board, id), n).unwrap();
        }
        let cards = deck(&conn, &d.id).unwrap().unwrap().cards;
        let sections = arrange(&cards, group, sort, Marketplace::TcgPlayer);
        for section in &sections {
            let copies: u32 = section.groups.iter().map(|g| g.copies).sum();
            assert_eq!(copies, section.copies);
        }
        (sections.into_iter())
            .flat_map(|s| s.groups.into_iter().map(move |g| (s.board, g)))
            .map(|(board, g)| {
                let label = (g.key).map_or_else(|| board.as_str().into(), |k| k.label());
                let ids = g.cards.iter().map(|&ix| cards[ix].card_id.clone());
                (label, ids.collect())
            })
            .collect()
    }

    fn groups<'a>(all: &[(&'a str, &[&'a str])]) -> Vec<(String, Vec<String>)> {
        (all.iter())
            .map(|(label, ids)| {
                let ids = ids.iter().map(|id| id.to_string()).collect();
                (label.to_string(), ids)
            })
            .collect()
    }

    #[test]
    fn groups_have_an_order_of_their_own() {
        let name = Sort::default();
        assert_eq!(
            arranged(GroupBy::Type, name),
            groups(&[
                ("Creatures", &["guide", "elf"]),
                ("Instants", &["cs", "bolt-2xm", "bolt-m10"]),
                ("Lands", &["mountain"]),
                ("side", &["cs", "elf"]),
            ])
        );
        assert_eq!(
            arranged(GroupBy::ManaValue, name),
            groups(&[
                ("Mana value 1", &["guide", "bolt-2xm", "bolt-m10", "elf"]),
                ("Mana value 2", &["cs"]),
                ("Lands", &["mountain"]),
                ("side", &["cs", "elf"]),
            ])
        );
        assert_eq!(
            arranged(GroupBy::Color, name),
            groups(&[
                ("Blue", &["cs"]),
                ("Red", &["guide", "bolt-2xm", "bolt-m10"]),
                ("Green", &["elf"]),
                ("Lands", &["mountain"]),
                ("side", &["cs", "elf"]),
            ])
        );
        let sets = arranged(GroupBy::Set, name);
        assert_eq!(sets.last().unwrap().0, "side");
        assert_eq!(arranged(GroupBy::Nothing, name).len(), 2);
    }

    #[test]
    fn a_card_is_in_each_of_its_categories() {
        let conn = catalog();
        let d = create_deck(&conn, "Mine", None).unwrap();
        for (id, n) in [("bolt-m10", 4), ("guide", 2), ("elf", 1), ("mountain", 20)] {
            add_card(&conn, &d.id, &Slot::new(Board::Main, id), n).unwrap();
        }
        add_card(&conn, &d.id, &Slot::new(Board::Sideboard, "elf"), 3).unwrap();
        // As two devices may have spelled it.
        for (card, names) in [
            ("o-bolt", r#"["Burn","Removal"]"#),
            ("o-guide", r#"["burn"]"#),
        ] {
            let sql = "INSERT INTO deck_categories VALUES (?1, ?2, ?3)";
            conn.execute(sql, [&d.id, card, names]).unwrap();
        }
        let cards = deck(&conn, &d.id).unwrap().unwrap().cards;
        let by = |cards: &[DeckCard]| {
            arrange(
                cards,
                GroupBy::Category,
                Sort::default(),
                Marketplace::TcgPlayer,
            )
        };
        let sections = by(&cards);
        assert_eq!((sections[0].copies, sections[1].copies), (27, 3));
        assert_eq!(
            sections[1].groups[0].key, None,
            "only the main deck is split"
        );
        let main: Vec<_> = (sections[0].groups.iter())
            .map(|g| {
                let key = g.key.as_ref().unwrap();
                (key.label(), g.copies, key.category().is_some())
            })
            .collect();
        let main: Vec<_> = main.iter().map(|(l, n, c)| (l.as_str(), *n, *c)).collect();
        assert_eq!(
            main,
            [
                ("burn", 6, true),
                ("Removal", 4, true),
                ("Uncategorized", 1, false),
                ("Lands", 20, false),
            ]
        );
    }

    #[test]
    fn a_set_is_one_group_whenever_its_cards_came_out() {
        let conn = catalog();
        conn.execute(
            "UPDATE cards SET set_code = 'sld', set_name = 'Secret Lair' WHERE id IN ('guide', 'cs')",
            [],
        )
        .unwrap();
        let d = create_deck(&conn, "Sets", None).unwrap();
        for id in ["guide", "cs", "elf"] {
            add_card(&conn, &d.id, &Slot::new(Board::Main, id), 1).unwrap();
        }
        let cards = deck(&conn, &d.id).unwrap().unwrap().cards;
        let sections = arrange(
            &cards,
            GroupBy::Set,
            Sort::default(),
            Marketplace::TcgPlayer,
        );
        let got: Vec<_> = (sections[0].groups.iter())
            .map(|g| (g.key.as_ref().unwrap().label(), g.copies))
            .collect();
        // From 2009 and 2021, with one from 2018 in between.
        assert_eq!(got, [("M19".into(), 1), ("Secret Lair".into(), 2)]);
    }

    #[test]
    fn cards_sort_within_their_group_on_every_board() {
        let sorted = |sort| arranged(GroupBy::Nothing, sort);
        let quantity = Sort::new(SortBy::Quantity);
        assert!(quantity.descending);
        assert_eq!(
            sorted(quantity),
            groups(&[
                (
                    "main",
                    &["mountain", "guide", "bolt-m10", "cs", "elf", "bolt-2xm"]
                ),
                ("side", &["elf", "cs"]),
            ])
        );
        assert_eq!(
            sorted(quantity.pick(SortBy::Quantity))[1].1,
            ["cs", "elf"],
            "the other way round"
        );
        // Lands are last whichever way it goes.
        let mana = Sort::new(SortBy::ManaValue);
        assert_eq!(
            sorted(mana)[0].1,
            ["guide", "bolt-2xm", "bolt-m10", "elf", "cs", "mountain"]
        );
        assert_eq!(
            sorted(mana.pick(SortBy::ManaValue))[0].1,
            ["cs", "guide", "bolt-2xm", "bolt-m10", "elf", "mountain"]
        );
    }

    #[test]
    fn settings_round_trip() {
        for by in GroupBy::ALL {
            assert_eq!(GroupBy::from_key(by.as_str()), Some(by));
        }
        for by in SortBy::ALL {
            for descending in [false, true] {
                let sort = Sort { by, descending };
                assert_eq!(Sort::from_key(&sort.to_key()), Some(sort));
            }
        }
        assert_eq!(Sort::from_key("-nope"), None);
    }

    #[test]
    fn rarities_are_named() {
        let key = |r: &str| GroupKey::Rarity(Reverse(rarity_rank(r)), r.into());
        assert_eq!(key("mythic").label(), "Mythic");
        assert!(key("mythic") < key("common"));
    }

    #[test]
    fn the_front_face_decides_the_type() {
        let of = |line| TypeGroup::of(Some(line));
        assert_eq!(of("Artifact Creature — Golem"), TypeGroup::Creatures);
        assert_eq!(of("Instant // Land"), TypeGroup::Instants);
        assert_eq!(of("Artifact Land"), TypeGroup::Lands);
        assert_eq!(TypeGroup::of(None), TypeGroup::Other);
    }
}
