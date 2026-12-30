//! Read API over the catalog's set list: every set Scryfall knows about,
//! announced ones included, and their layout on a release timeline.
//! (Downloading and importing the list lives in [`crate::catalog`].)

use std::collections::HashMap;

use rusqlite::{Connection, OptionalExtension as _, Row};

use crate::cards::{SUMMARY_COLUMNS, summary_row};
use crate::model::{CardSummary, Finish, Marketplace, text};
use crate::{date, drops};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CardSet {
    /// Lowercase.
    pub code: String,
    pub name: String,
    /// Scryfall's `set_type`, e.g. `expansion`, `draft_innovation`.
    pub set_type: String,
    /// `YYYY-MM-DD`; `None` if Scryfall has no date (yet).
    pub released_at: Option<String>,
    /// The set this one accompanies (tokens, promos, Commander decks, …).
    pub parent_set_code: Option<String>,
    /// Only on Arena or MTGO.
    pub digital: bool,
    /// Cards known so far; grows while a set is being previewed.
    pub card_count: u32,
    /// The set symbol (SVG). Companion sets often share their parent's.
    pub icon_svg_uri: Option<String>,
    /// Not a set of its own but one Secret Lair drop, known by its `name`:
    /// `code` is that of the set all drops are in. See [`with_drops`].
    pub is_drop: bool,
}

impl CardSet {
    /// Release date as days since 1970-01-01.
    pub fn release_day(&self) -> Option<i32> {
        self.released_at.as_deref().and_then(date::parse_ymd)
    }

    /// Not out yet on `today`, or without a known release date.
    pub fn is_upcoming(&self, today: i32) -> bool {
        self.release_day().is_none_or(|day| day > today)
    }

    /// Whether `query` is part of the name (ignoring case, accents, spaces
    /// and punctuation) or starts the code. A blank query matches. Drops are
    /// also found as "Secret Lair".
    pub fn matches(&self, query: &str) -> bool {
        let folded = text::fold(query);
        if folded.is_empty() {
            return query.trim().is_empty();
        }
        let name = if self.is_drop {
            text::fold(&format!("Secret Lair {}", self.name))
        } else {
            text::fold(&self.name)
        };
        name.contains(&folded) || self.code.starts_with(&query.trim().to_lowercase())
    }

    /// The set type for people: `draft_innovation` → `Draft innovation`.
    pub fn type_label(&self) -> String {
        if self.is_drop {
            return "Secret Lair drop".to_string();
        }
        let label = self.set_type.replace('_', " ");
        let mut chars = label.chars();
        match chars.next() {
            Some(first) => first.to_uppercase().chain(chars).collect(),
            None => label,
        }
    }
}

const SET_COLUMNS: &str = "code, name, set_type, released_at, parent_set_code, digital,
                card_count, icon_svg_uri";

fn set_row(r: &Row) -> rusqlite::Result<CardSet> {
    Ok(CardSet {
        code: r.get(0)?,
        name: r.get(1)?,
        set_type: r.get(2)?,
        released_at: r.get(3)?,
        parent_set_code: r.get(4)?,
        digital: r.get(5)?,
        card_count: r.get(6)?,
        icon_svg_uri: r.get(7)?,
        is_drop: false,
    })
}

/// Every set, newest first.
pub fn list(conn: &Connection) -> rusqlite::Result<Vec<CardSet>> {
    conn.prepare_cached(&format!(
        "SELECT {SET_COLUMNS}
         FROM sets
         ORDER BY released_at DESC, name, code"
    ))?
    .query_map([], set_row)?
    .collect()
}

/// [`list`], then every Secret Lair drop as if it were a set, so each is found
/// by its own name and date. The set with all of them is still there, as not
/// every card is known to be from a drop.
pub fn with_drops(conn: &Connection) -> rusqlite::Result<Vec<CardSet>> {
    let mut sets = list(conn)?;
    sets.append(&mut drops::list(conn)?);
    Ok(sets)
}

/// The set `code` (lowercase), if it's known.
pub fn get(conn: &Connection, code: &str) -> rusqlite::Result<Option<CardSet>> {
    conn.prepare_cached(&format!("SELECT {SET_COLUMNS} FROM sets WHERE code = ?1"))?
        .query_row([code], set_row)
        .optional()
}

/// What there is of `set` now, a drop included, if it's still known.
pub fn current(conn: &Connection, set: &CardSet) -> rusqlite::Result<Option<CardSet>> {
    if set.is_drop {
        let drops = drops::list(conn)?;
        return Ok(drops.into_iter().find(|drop| drop.name == set.name));
    }
    get(conn, &set.code)
}

/// Every printing in `set`, tokens and other extras
/// included, in collector number order: numerically (`"9"` < `"10"`), then
/// as text (`"10"` < `"10a"`). Other-language printings are left out.
pub fn cards(conn: &Connection, set: &CardSet) -> rusqlite::Result<Vec<CardSummary>> {
    if set.is_drop {
        return drops::cards(conn, &set.name);
    }
    conn.prepare_cached(&format!(
        "SELECT {SUMMARY_COLUMNS}
         FROM cards c
         LEFT JOIN card_images i ON i.card_id = c.id
         WHERE c.set_code = ?1 AND c.is_default = 1
         ORDER BY CAST(c.collector_number AS INTEGER), c.collector_number"
    ))?
    .query_map([&set.code], summary_row)?
    .collect()
}

/// What the cards of a set cost on one marketplace, each printing in the cheaper
/// of its finishes. Those without a price don't count.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct SetPrice {
    /// Every printing.
    pub total: f64,
    /// Every card once, in its cheapest printing in the set.
    pub one_of_each: f64,
    /// Printings with a price, and without one.
    pub priced: u32,
    pub unpriced: u32,
}

/// The price of a set with these [`cards`].
pub fn price(cards: &[CardSummary], market: Marketplace) -> SetPrice {
    let mut price = SetPrice::default();
    let mut cheapest: HashMap<&str, f64> = HashMap::new();
    for card in cards {
        let finishes = [Finish::Nonfoil, Finish::Foil];
        let known = finishes.iter().filter_map(|f| card.prices.on(market, *f));
        let Some(cost) = known.reduce(f64::min) else {
            price.unpriced += 1;
            continue;
        };
        price.priced += 1;
        price.total += cost;
        cheapest
            .entry(card.oracle_id.as_deref().unwrap_or(&card.id))
            .and_modify(|c| *c = c.min(cost))
            .or_insert(cost);
    }
    price.one_of_each = cheapest.values().sum();
    price
}

/// A set to feature, see [`featured`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Featured {
    pub set: CardSet,
    /// The art of one of its cards, if any is known.
    pub art: Option<String>,
}

/// Kinds of sets that are releases of their own, rather than promos, tokens,
/// box sets and the like.
const RELEASES: [&str; 6] = [
    "core",
    "expansion",
    "masters",
    "draft_innovation",
    "commander",
    "eternal",
];

/// `limit` big paper releases in the order they come out: the latest one that
/// is out, then the next ones, undated ones last. If fewer are announced, more
/// of those that are out come first.
pub fn featured(conn: &Connection, today: i32, limit: usize) -> rusqlite::Result<Vec<Featured>> {
    let (mut upcoming, mut sets): (Vec<_>, Vec<_>) = list(conn)?
        .into_iter()
        .filter(|s| {
            !s.digital && s.parent_set_code.is_none() && RELEASES.contains(&s.set_type.as_str())
        })
        .partition(|s| s.is_upcoming(today));
    // Already newest first.
    sets.truncate(limit.saturating_sub(upcoming.len()).max(1));
    sets.reverse();
    upcoming.sort_by_key(|s| s.release_day().unwrap_or(i32::MAX));
    sets.append(&mut upcoming);
    sets.truncate(limit);

    // The art of a face-of-the-set card: the rarest, legendary ones first.
    let mut art = conn.prepare_cached(
        "SELECT i.art_crop
         FROM cards c JOIN card_images i ON i.card_id = c.id
         WHERE c.set_code = ?1 AND c.is_default = 1 AND i.art_crop IS NOT NULL
         ORDER BY CASE c.rarity WHEN 'mythic' THEN 0 WHEN 'rare' THEN 1 ELSE 2 END,
                  coalesce(c.type_line, '') NOT LIKE 'Legendary%Creature%',
                  CAST(c.collector_number AS INTEGER), c.collector_number
         LIMIT 1",
    )?;
    sets.into_iter()
        .map(|set| {
            let art = art.query_row([&set.code], |r| r.get(0)).optional()?;
            Ok(Featured { set, art })
        })
        .collect()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Period {
    /// Not released yet, or no date known.
    Upcoming,
    Year(i64),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Section {
    pub period: Period,
    /// In display order, each with its nesting depth: a set directly
    /// follows its parent (or the parent's earlier children), one deeper.
    pub sets: Vec<(CardSet, usize)>,
}

/// Lay out `sets` as a timeline: upcoming sets first, soonest at the top and
/// undated ones last, then released sets by year, newest first.
///
/// Sets nest under their parent, but only within a section: one that comes
/// out in another year than its parent (or whose parent isn't in `sets`)
/// stands on its own, so it's found where its date says.
pub fn timeline(mut sets: Vec<CardSet>, today: i32) -> Vec<Section> {
    // Stable, so sets of the same day keep their order.
    sets.sort_by_key(|s| match s.release_day() {
        Some(day) if day > today => (0, day),
        None => (1, 0),
        Some(day) => (2, -day),
    });
    let mut sections: Vec<(Period, Vec<CardSet>)> = Vec::new();
    for set in sets {
        let period = match set.release_day() {
            Some(day) if day <= today => Period::Year(date::civil_from_days(day.into()).0),
            _ => Period::Upcoming,
        };
        match sections.last_mut() {
            Some((p, sets)) if *p == period => sets.push(set),
            _ => sections.push((period, vec![set])),
        }
    }
    sections
        .into_iter()
        .map(|(period, sets)| Section {
            period,
            sets: nest(sets),
        })
        .collect()
}

/// Reorder `sets` so each follows its parent, keeping the order otherwise.
fn nest(sets: Vec<CardSet>) -> Vec<(CardSet, usize)> {
    let index: HashMap<&str, usize> = sets
        .iter()
        .enumerate()
        .map(|(i, s)| (s.code.as_str(), i))
        .collect();
    let parents: Vec<Option<usize>> = sets
        .iter()
        .map(|s| index.get(s.parent_set_code.as_deref()?).copied())
        .collect();
    let mut children = vec![Vec::new(); sets.len()];
    for (i, parent) in parents.iter().enumerate() {
        if let Some(p) = parent {
            children[*p].push(i);
        }
    }

    let mut sets: Vec<Option<CardSet>> = sets.into_iter().map(Some).collect();
    let mut out = Vec::with_capacity(sets.len());
    // Top-level sets first. The second pass only finds something if parents
    // form a cycle, which must not make sets disappear.
    let roots = (0..sets.len()).filter(|i| parents[*i].is_none());
    for root in roots.chain(0..sets.len()) {
        let mut stack = vec![(root, 0)];
        while let Some((i, depth)) = stack.pop() {
            let Some(set) = sets[i].take() else { continue };
            out.push((set, depth));
            stack.extend(children[i].iter().rev().map(|c| (*c, depth + 1)));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db;

    fn set(code: &str, released_at: Option<&str>, parent: Option<&str>) -> CardSet {
        CardSet {
            code: code.into(),
            name: code.to_uppercase(),
            set_type: "expansion".into(),
            released_at: released_at.map(Into::into),
            parent_set_code: parent.map(Into::into),
            digital: false,
            card_count: 1,
            icon_svg_uri: None,
            is_drop: false,
        }
    }

    fn layout(sets: Vec<CardSet>) -> Vec<(Period, Vec<(String, usize)>)> {
        let today = date::parse_ymd("2026-12-15").unwrap();
        timeline(sets, today)
            .into_iter()
            .map(|s| {
                let sets = s.sets.into_iter().map(|(s, d)| (s.code, d)).collect();
                (s.period, sets)
            })
            .collect()
    }

    fn codes(list: &[(&str, usize)]) -> Vec<(String, usize)> {
        list.iter().map(|(c, d)| (c.to_string(), *d)).collect()
    }

    #[test]
    fn one_set_by_its_code() {
        let conn = db::open_in_memory().unwrap();
        conn.execute_batch(
            "INSERT INTO sets (code, name, set_type, digital, card_count)
             VALUES ('fdn', 'Foundations', 'core', 0, 1)",
        )
        .unwrap();
        let name = |code| get(&conn, code).unwrap().map(|set| set.name);
        assert_eq!(name("fdn").as_deref(), Some("Foundations"));
        assert_eq!(name("xyz"), None);
    }

    #[test]
    fn a_set_has_a_price() {
        let conn = db::open_in_memory().unwrap();
        // A card in two printings, one only in foil, one cheaper in foil, one
        // without a price and one of another set.
        conn.execute_batch(
            "INSERT INTO sets (code, name, set_type, digital, card_count)
             VALUES ('fdn', 'Foundations', 'core', 0, 5);
             INSERT INTO cards (id, oracle_id, name, name_folded, lang, layout, set_code, set_name,
                                collector_number, rarity, released_at, usd, usd_foil, eur)
             VALUES
               ('a', 'one', 'One', 'one', 'en', 'normal', 'fdn', '', '1', 'rare', '', 2, 9, 4),
               ('b', 'one', 'One', 'one', 'en', 'normal', 'fdn', '', '2', 'rare', '', NULL, 50, NULL),
               ('c', 'two', 'Two', 'two', 'en', 'normal', 'fdn', '', '3', 'rare', '', 8, 5, NULL),
               ('d', NULL, 'Three', 'three', 'en', 'normal', 'fdn', '', '4', 'rare', '', 1, NULL, NULL),
               ('e', 'four', 'Four', 'four', 'en', 'normal', 'fdn', '', '5', 'rare', '', NULL, NULL, NULL),
               ('f', 'five', 'Five', 'five', 'en', 'normal', 'xyz', '', '1', 'rare', '', 100, NULL, 100);",
        )
        .unwrap();
        let cards = cards(&conn, &get(&conn, "fdn").unwrap().unwrap()).unwrap();
        assert_eq!(
            price(&cards, Marketplace::TcgPlayer),
            SetPrice {
                total: 58.,
                one_of_each: 8.,
                priced: 4,
                unpriced: 1,
            }
        );
        assert_eq!(
            price(&cards, Marketplace::Cardmarket),
            SetPrice {
                total: 4.,
                one_of_each: 4.,
                priced: 1,
                unpriced: 4,
            }
        );
    }

    #[test]
    fn upcoming_first_then_years() {
        let sets = vec![
            set("old", Some("2025-03-01"), None),
            set("later", Some("2027-04-09"), None),
            set("undated", None, None),
            set("soon", Some("2026-12-16"), None),
            set("today", Some("2026-12-15"), None),
            set("recent", Some("2026-01-01"), None),
        ];
        assert_eq!(
            layout(sets),
            [
                (
                    Period::Upcoming,
                    codes(&[("soon", 0), ("later", 0), ("undated", 0)])
                ),
                (Period::Year(2026), codes(&[("today", 0), ("recent", 0)])),
                (Period::Year(2025), codes(&[("old", 0)])),
            ]
        );
    }

    #[test]
    fn nests_under_the_parent_within_a_section() {
        let day = Some("2026-11-13");
        let sets = vec![
            // The parent may come later in the list, and nest itself.
            set("ttrc", day, Some("trc")),
            set("trc", day, Some("trk")),
            set("other", day, None),
            set("trk", day, None),
            set("sds", day, Some("trk")),
            // Out in another year than its parent.
            set("late", Some("2027-01-01"), Some("trk")),
            // Parent not listed (e.g. filtered out).
            set("orphan", day, Some("gone")),
        ];
        assert_eq!(
            layout(sets),
            [
                (Period::Upcoming, codes(&[("late", 0)])),
                (
                    Period::Year(2026),
                    codes(&[
                        ("other", 0),
                        ("trk", 0),
                        ("trc", 1),
                        ("ttrc", 2),
                        ("sds", 1),
                        ("orphan", 0),
                    ])
                ),
            ]
        );
    }

    #[test]
    fn parent_cycles_keep_every_set() {
        let day = Some("2026-01-01");
        let sets = vec![
            set("a", day, Some("b")),
            set("b", day, Some("a")),
            set("c", day, Some("c")),
        ];
        assert_eq!(
            layout(sets),
            [(Period::Year(2026), codes(&[("a", 0), ("b", 1), ("c", 0)]))]
        );
    }

    #[test]
    fn matches_name_or_code() {
        let mut s = set("trk", None, None);
        s.name = "Star Trek: Déjà Vu".into();
        for q in ["", "  ", "star trek", "TREKDEJA", "trk", " TR ", "vu"] {
            assert!(s.matches(q), "{q:?}");
        }
        for q in ["rk", "wars", "?!"] {
            assert!(!s.matches(q), "{q:?}");
        }
    }

    #[test]
    fn type_labels() {
        let mut s = set("mh3", None, None);
        s.set_type = "draft_innovation".into();
        assert_eq!(s.type_label(), "Draft innovation");
    }

    #[test]
    fn cards_of_a_set() {
        let conn = db::open_in_memory().unwrap();
        let add = |id: &str, set: &str, number: &str, layout: &str, is_default: bool| {
            conn.execute(
                "INSERT INTO cards (id, oracle_id, name, name_folded, lang, layout, set_code,
                                    set_name, collector_number, rarity, released_at, is_default)
                 VALUES (?1, 'same', 'Opt', 'opt', 'en', ?4, ?2, 'S', ?3, 'common',
                         '2026-01-01', ?5)",
                rusqlite::params![id, set, number, layout, is_default],
            )
            .unwrap();
        };
        add("ten-a", "s", "10a", "normal", true);
        add("ten", "s", "10", "normal", true);
        add("nine", "s", "9", "normal", true);
        add("token", "s", "11", "token", true);
        add("japanese", "s", "9", "normal", false);
        add("elsewhere", "t", "1", "normal", true);
        let ids: Vec<String> = cards(&conn, &set("s", None, None))
            .unwrap()
            .into_iter()
            .map(|c| c.id)
            .collect();
        // Every printing, though they're all the same card.
        assert_eq!(ids, ["nine", "ten", "ten-a", "token"]);
        assert!(cards(&conn, &set("nope", None, None)).unwrap().is_empty());
    }

    #[test]
    fn features_the_next_big_releases() {
        let conn = db::open_in_memory().unwrap();
        conn.execute_batch(
            "INSERT INTO sets (code, name, set_type, released_at, parent_set_code, digital)
             VALUES ('old', 'Old', 'expansion', '2026-08-14', NULL, 0),
                    ('new', 'New', 'masters', '2026-11-13', NULL, 0),
                    ('soon', 'Soon', 'expansion', '2027-02-05', NULL, 0),
                    ('sooc', 'Soon Commander', 'commander', '2027-02-05', 'soon', 0),
                    ('later', 'Later', 'expansion', '2027-04-09', NULL, 0),
                    ('someday', 'Someday', 'expansion', NULL, NULL, 0),
                    ('promo', 'Promos', 'promo', '2027-01-01', NULL, 0),
                    ('arena', 'Arena', 'expansion', '2027-01-01', NULL, 1);",
        )
        .unwrap();
        let add = |id: &str, number: &str, rarity: &str, type_line: &str, art: Option<&str>| {
            conn.execute(
                "INSERT INTO cards (id, name, name_folded, lang, layout, set_code, set_name,
                                    collector_number, rarity, released_at, type_line)
                 VALUES (?1, ?1, ?1, 'en', 'normal', 'soon', 'Soon', ?2, ?3, '2027-02-05', ?4)",
                rusqlite::params![id, number, rarity, type_line],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO card_images (card_id, art_crop) VALUES (?1, ?2)",
                rusqlite::params![id, art],
            )
            .unwrap();
        };
        add("land", "1", "common", "Land", Some("land"));
        add("artifact", "2", "mythic", "Artifact", Some("artifact"));
        add("blank", "3", "mythic", "Legendary Creature — Cat", None);
        add(
            "hero",
            "10",
            "mythic",
            "Legendary Creature — Elf",
            Some("hero"),
        );

        let today = date::parse_ymd("2026-12-21").unwrap();
        let featured = |limit| featured(&conn, today, limit).unwrap();
        let codes =
            |limit| -> Vec<String> { featured(limit).into_iter().map(|f| f.set.code).collect() };
        assert_eq!(codes(9), ["old", "new", "soon", "later", "someday"]);
        assert_eq!(codes(5), ["old", "new", "soon", "later", "someday"]);
        // The latest is always there.
        assert_eq!(codes(3), ["new", "soon", "later"]);
        assert_eq!(codes(1), ["new"]);
        let two = featured(2);
        assert_eq!(two[0].art, None);
        assert_eq!(two[1].art.as_deref(), Some("hero"));
    }

    #[test]
    fn lists_newest_first() {
        let conn = db::open_in_memory().unwrap();
        conn.execute_batch(
            "INSERT INTO sets (code, name, set_type, released_at, parent_set_code, digital,
                               card_count, icon_svg_uri) VALUES
                 ('old', 'Old', 'core', '1993-08-05', NULL, 0, 295, NULL),
                 ('ynew', 'New', 'alchemy', '2027-01-01', 'old', 1, 3, 'https://x/new.svg')",
        )
        .unwrap();
        let sets = list(&conn).unwrap();
        assert_eq!(sets.len(), 2);
        assert_eq!(
            sets[0],
            CardSet {
                code: "ynew".into(),
                name: "New".into(),
                set_type: "alchemy".into(),
                released_at: Some("2027-01-01".into()),
                parent_set_code: Some("old".into()),
                digital: true,
                card_count: 3,
                icon_svg_uri: Some("https://x/new.svg".into()),
                is_drop: false,
            }
        );
        assert_eq!(sets[1].code, "old");
    }
}
