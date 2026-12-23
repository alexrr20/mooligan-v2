//! What a deck costs, and what it could cost.

use std::collections::HashMap;

use rusqlite::Connection;

use super::{DeckCard, DeckList};
use crate::model::Board;

/// Prices of a deck in USD. The maybeboard doesn't count, nor do cards
/// without a price.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct DeckPrice {
    /// Every card, in the printing and finish it's in the deck with.
    pub total: f64,
    /// The sideboard's part of the total.
    pub sideboard: f64,
    /// The total without the basic lands.
    pub without_basics: f64,
    /// With the cheapest printing and finish of every card.
    pub cheapest: f64,
    /// The copies that aren't in the collection in any printing.
    pub missing: f64,
    /// Copies the total leaves out, as their price isn't known.
    pub unpriced: u32,
}

/// Prices of a deck of which `owned` copies are in the collection
/// ([`super::owned_counts`]).
pub fn price(
    conn: &Connection,
    list: &DeckList,
    owned: &HashMap<String, u32>,
) -> rusqlite::Result<DeckPrice> {
    let mut price = DeckPrice::default();
    // Copies owned that no slot has used yet.
    let mut left = owned.clone();
    for card in list.cards.iter().filter(|c| c.board != Board::Maybe) {
        let quantity = f64::from(card.quantity);
        let unit = card.unit_usd();
        // The deck's own may be of a kind `cheapest` leaves out.
        let cheapest = (cheapest(conn, &card.oracle_id)?.into_iter())
            .chain(unit)
            .reduce(f64::min);
        price.cheapest += quantity * cheapest.unwrap_or(0.);

        let mut missing = card.quantity;
        if let Some(left) = left.get_mut(&card.oracle_id) {
            let used = missing.min(*left);
            *left -= used;
            missing -= used;
        }
        let Some(unit) = unit else {
            price.unpriced += card.quantity;
            continue;
        };
        price.total += quantity * unit;
        price.missing += f64::from(missing) * unit;
        if card.board == Board::Sideboard {
            price.sideboard += quantity * unit;
        }
        if !is_basic_land(card) {
            price.without_basics += quantity * unit;
        }
    }
    Ok(price)
}

/// The lowest price of a card, in any printing and finish. As in a search,
/// other languages don't count, nor does what can't be played with: digital
/// and oversized cards, and memorabilia like the World Championship decks.
fn cheapest(conn: &Connection, oracle_id: &str) -> rusqlite::Result<Option<f64>> {
    conn.prepare_cached(
        "SELECT min(min(ifnull(usd, usd_foil), ifnull(usd_foil, usd))) FROM cards
         WHERE oracle_id = ?1 AND is_default = 1 AND digital = 0 AND oversized = 0
           AND set_type != 'memorabilia'",
    )?
    .query_row([oracle_id], |r| r.get(0))
}

fn is_basic_land(card: &DeckCard) -> bool {
    (card.card.as_ref())
        .and_then(|c| c.type_line.as_deref())
        .is_some_and(|t| t.starts_with("Basic ") && super::is_land(Some(t)))
}
