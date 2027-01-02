//! The decks as the sites' APIs write them, turned into card lists.

use std::collections::{BTreeMap, HashSet};

use serde::Deserialize;

use super::{Listing, SiteDeck};
use crate::category;
use crate::decklist::header_board;
use crate::model::{Board, color};

/// What the sites say about a card of a deck.
struct Line<'a> {
    board: Board,
    quantity: u32,
    name: &'a str,
    set: &'a str,
    number: &'a str,
    /// `*F*` or `*E*`.
    finish: &'static str,
    /// What it's in the deck for, in its owner's words.
    categories: Vec<String>,
}

fn deck(name: Option<String>, format: Option<&'static str>, lines: &[Line]) -> SiteDeck {
    let mut boards: BTreeMap<Board, String> = BTreeMap::new();
    for line in lines.iter().filter(|l| l.quantity > 0) {
        let mut text = format!("{} {}", line.quantity, line.name);
        if !line.set.is_empty() {
            text += &format!(" ({}) {}", line.set.to_uppercase(), line.number);
        }
        // Everything a site says stays on its line.
        let words: Vec<&str> = text.split_whitespace().chain([line.finish]).collect();
        let board = boards.entry(line.board).or_default();
        board.push_str(words.join(" ").trim_end());
        if !line.categories.is_empty() {
            board.push_str(&format!(" [{}]", line.categories.join(",")));
        }
        board.push('\n');
    }
    let sections: Vec<String> = (Board::ALL.into_iter())
        .filter_map(|board| {
            let header = match board {
                Board::Main => "Deck",
                board => board.display_name(),
            };
            Some(format!("{header}\n{}", boards.get(&board)?))
        })
        .collect();
    SiteDeck {
        name: name.filter(|n| !n.trim().is_empty()),
        format,
        text: sections.join("\n"),
        likes: 0,
    }
}

// ---------------------------------------------------------------------------
// Archidekt

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Archidekt {
    name: Option<String>,
    deck_format: Option<u32>,
    points: Option<i64>,
    #[serde(default)]
    categories: Vec<ArchidektCategory>,
    cards: Vec<ArchidektCard>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ArchidektCategory {
    name: String,
    included_in_deck: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ArchidektCard {
    quantity: u32,
    /// The finish.
    modifier: Option<String>,
    /// The first is the one the card is shown under.
    categories: Option<Vec<String>>,
    companion: Option<bool>,
    deleted_at: Option<String>,
    card: ArchidektPrinting,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ArchidektPrinting {
    collector_number: Option<String>,
    edition: ArchidektEdition,
    oracle_card: ArchidektOracle,
}

#[derive(Deserialize)]
struct ArchidektEdition {
    editioncode: String,
}

#[derive(Deserialize)]
struct ArchidektOracle {
    name: String,
}

pub(super) fn archidekt(json: &str) -> serde_json::Result<SiteDeck> {
    let from: Archidekt = serde_json::from_str(json)?;
    let left_out: HashSet<&str> = (from.categories.iter())
        .filter(|c| !c.included_in_deck)
        .map(|c| c.name.as_str())
        .collect();
    let lines: Vec<Line> = (from.cards.iter())
        .filter(|c| c.deleted_at.is_none())
        .map(|c| {
            let category = (c.categories.iter().flatten().next()).map_or("", String::as_str);
            Line {
                board: match header_board(category) {
                    _ if c.companion == Some(true) => Board::Companion,
                    Some(board) => board,
                    None if left_out.contains(category) => Board::Maybe,
                    None => Board::Main,
                },
                quantity: c.quantity,
                name: &c.card.oracle_card.name,
                set: &c.card.edition.editioncode,
                number: c.card.collector_number.as_deref().unwrap_or(""),
                finish: match c.modifier.as_deref() {
                    Some("Foil") => "*F*",
                    Some("Etched") => "*E*",
                    _ => "",
                },
                categories: (c.categories.iter().flatten())
                    .filter(|c| header_board(c).is_none())
                    .filter_map(|c| category::name(c))
                    .collect(),
            }
        })
        .collect();
    let format = from.deck_format.and_then(archidekt_format);
    Ok(SiteDeck {
        likes: from.points.unwrap_or(0),
        ..deck(from.name.clone(), format, &lines)
    })
}

#[derive(Deserialize)]
struct ArchidektSearch {
    results: Vec<ArchidektListing>,
}

#[derive(Deserialize)]
struct ArchidektListing {
    id: i64,
    name: String,
    size: Option<u32>,
    #[serde(rename = "viewCount", default)]
    views: i64,
    #[serde(default)]
    comments: i64,
    /// Symbols of each color in the costs.
    colors: Option<BTreeMap<String, u32>>,
    tags: Option<Vec<ArchidektTag>>,
    #[serde(default)]
    private: bool,
    #[serde(default)]
    unlisted: bool,
    owner: ArchidektOwner,
}

#[derive(Deserialize)]
struct ArchidektTag {
    name: String,
}

#[derive(Deserialize)]
struct ArchidektOwner {
    username: String,
}

pub(super) fn archidekt_search(json: &str) -> serde_json::Result<Vec<Listing>> {
    let from: ArchidektSearch = serde_json::from_str(json)?;
    Ok((from.results.into_iter())
        .filter(|d| !d.private && !d.unlisted)
        .map(|d| Listing {
            id: d.id,
            name: d.name,
            owner: d.owner.username,
            views: d.views,
            comments: d.comments,
            size: d.size.unwrap_or(0),
            // Should it stop saying, the deck may be of any.
            colors: d.colors.map_or(color::ALL, |colors| {
                let has = colors.iter().filter(|(_, n)| **n > 0);
                color::from_letters(has.map(|(letter, _)| letter.as_str()))
            }),
            tags: (d.tags.into_iter().flatten()).map(|t| t.name).collect(),
        })
        .collect())
}

/// Its numbers for the formats there are here.
fn archidekt_format(id: u32) -> Option<&'static str> {
    Some(match id {
        1 => "standard",
        2 => "modern",
        3 => "commander",
        4 => "legacy",
        5 => "vintage",
        6 => "pauper",
        9 => "future",
        10 => "penny",
        11 | 12 => "duel",
        13 => "standardbrawl",
        14 => "oathbreaker",
        15 => "pioneer",
        16 => "historic",
        17 => "paupercommander",
        18 => "alchemy",
        20 => "brawl",
        21 => "gladiator",
        22 => "premodern",
        23 => "predh",
        24 => "timeless",
        _ => return None,
    })
}

// ---------------------------------------------------------------------------
// Scryfall

#[derive(Deserialize)]
struct Scryfall {
    name: Option<String>,
    format: Option<String>,
    /// By section.
    entries: BTreeMap<String, Vec<ScryfallEntry>>,
}

#[derive(Deserialize)]
struct ScryfallEntry {
    count: Option<u32>,
    /// Whether the printing was picked, and isn't just the usual one.
    #[serde(default)]
    printing_specified: bool,
    finish: Option<String>,
    /// `None` for a line that's blank or not a card.
    card_digest: Option<ScryfallCard>,
}

#[derive(Deserialize)]
struct ScryfallCard {
    name: String,
    set: String,
    collector_number: String,
}

pub(super) fn scryfall(json: &str) -> serde_json::Result<SiteDeck> {
    let from: Scryfall = serde_json::from_str(json)?;
    let lines: Vec<Line> = (from.entries.iter())
        .flat_map(|(section, entries)| entries.iter().map(move |e| (section, e)))
        .filter_map(|(section, e)| {
            let card = e.card_digest.as_ref()?;
            let (set, number) = match e.printing_specified {
                true => (card.set.as_str(), card.collector_number.as_str()),
                false => ("", ""),
            };
            Some(Line {
                // The rest are kinds of main decks: `mainboard`, `lands`, ….
                board: header_board(section).unwrap_or(Board::Main),
                quantity: e.count.unwrap_or(1),
                name: &card.name,
                set,
                number,
                finish: match e.finish.as_deref() {
                    Some("foil") => "*F*",
                    Some("etched") => "*E*",
                    _ => "",
                },
                categories: Vec::new(),
            })
        })
        .collect();
    let format = from.format.as_deref().and_then(|format| {
        (crate::model::format::ALL.iter().copied()).find(|f| f.eq_ignore_ascii_case(format))
    });
    Ok(deck(from.name.clone(), format, &lines))
}
