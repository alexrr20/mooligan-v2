//! What a deck still needs from a store: the copies that aren't in the
//! collection, and how to get them into a store's cart.

use std::collections::HashMap;

use rusqlite::{Connection, OptionalExtension as _};

use super::price::{cheapest, is_basic_land};
use super::{DeckCard, DeckList};
use crate::model::{Board, Marketplace, encode};

/// The longest link TCGplayer takes is a little over 8,000 bytes.
const MAX_URL: usize = 8_000;

/// A card the collection doesn't have enough copies of.
#[derive(Debug, Clone, PartialEq)]
pub struct Missing {
    /// Of the first of the deck's printings.
    pub card_id: String,
    /// The card's, as decks lists have it: a double-faced card's front.
    pub name: String,
    /// Copies to get.
    pub quantity: u32,
    /// Copies the deck has.
    pub needed: u32,
    /// The lowest price of one, in any printing; see [`super::price`].
    pub price: Option<f64>,
    pub basic_land: bool,
}

/// The copies in each slot of the deck that aren't in the collection, of which
/// it has `owned` ([`super::owned_counts`]). Any printing will do, and what's
/// there goes to the first slots. The maybeboard needs none.
pub fn missing_copies<'a>(
    list: &'a DeckList,
    owned: &HashMap<String, u32>,
) -> impl Iterator<Item = (&'a DeckCard, u32)> {
    let mut left = owned.clone();
    (list.cards.iter())
        .filter(|c| c.board != Board::Maybe)
        .map(move |card| {
            let mut missing = card.quantity;
            if let Some(left) = left.get_mut(&card.oracle_id) {
                let used = missing.min(*left);
                *left -= used;
                missing -= used;
            }
            (card, missing)
        })
}

/// What's missing from a deck, by name. Cards that left the catalog can't be
/// told by name, so they aren't there.
pub fn missing(
    conn: &Connection,
    list: &DeckList,
    owned: &HashMap<String, u32>,
    market: Marketplace,
) -> rusqlite::Result<Vec<Missing>> {
    let mut cards: Vec<Missing> = Vec::new();
    let mut index: HashMap<&str, usize> = HashMap::new();
    for (card, copies) in missing_copies(list, owned) {
        let Some(summary) = &card.card else { continue };
        let i = match index.get(card.oracle_id.as_str()) {
            Some(i) => *i,
            None => {
                index.insert(&card.oracle_id, cards.len());
                cards.push(Missing {
                    card_id: summary.id.clone(),
                    name: listed_name(conn, &summary.id, &summary.name)?,
                    quantity: 0,
                    needed: 0,
                    price: cheapest(conn, &card.oracle_id, market)?
                        .or_else(|| card.unit_price(market)),
                    basic_land: is_basic_land(card),
                });
                cards.len() - 1
            }
        };
        cards[i].quantity += copies;
        cards[i].needed += card.quantity;
    }
    cards.retain(|c| c.quantity > 0);
    cards.sort_by_cached_key(|c| crate::model::text::fold(&c.name));
    Ok(cards)
}

pub(crate) fn listed_name(
    conn: &Connection,
    card_id: &str,
    name: &str,
) -> rusqlite::Result<String> {
    let layout: Option<String> = conn
        .prepare_cached("SELECT layout FROM cards WHERE id = ?1")?
        .query_row([card_id], |r| r.get(0))
        .optional()?;
    Ok(crate::decklist::listed_name(
        layout.as_deref().unwrap_or(""),
        name,
    ))
}

/// The cards as lines to paste in a store or anywhere: `4 Lightning Bolt`.
pub fn text<'a>(cards: impl IntoIterator<Item = &'a Missing>) -> String {
    (cards.into_iter())
        .map(|c| format!("{} {}\n", c.quantity, c.name))
        .collect()
}

/// How to buy a list of cards somewhere.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Cart {
    /// A page with the list filled in.
    Filled(String),
    /// A page to paste the list ([`text`]) on.
    Paste(String),
}

/// Where to buy `cards`, in whatever printings the store has.
pub fn cart<'a>(market: Marketplace, cards: impl IntoIterator<Item = &'a Missing>) -> Cart {
    match market {
        // Takes `<quantity> <name>`, with `||` between cards. It has its own
        // set codes, and one it doesn't know leaves the card out.
        Marketplace::TcgPlayer => {
            const PAGE: &str = "https://www.tcgplayer.com/massentry?productline=Magic";
            let lines: Vec<String> = (cards.into_iter())
                .map(|c| {
                    let front = c.name.split(" // ").next().unwrap_or(&c.name);
                    format!("{} {front}", c.quantity)
                })
                .collect();
            // Every reader of links takes `%20` for a space; not all take `+`.
            let list = encode(&lines.join("||")).replace('+', "%20");
            let url = format!("{PAGE}&c={list}");
            match url.len() <= MAX_URL {
                true => Cart::Filled(url),
                false => Cart::Paste(PAGE.into()),
            }
        }
        // Its wants lists take a pasted list, once signed in; nothing fills
        // them in.
        Marketplace::Cardmarket => Cart::Paste("https://www.cardmarket.com/en/Magic/Wants".into()),
    }
}
