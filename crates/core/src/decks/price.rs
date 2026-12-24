//! What a deck costs, and what it could cost.

use std::collections::HashMap;

use rusqlite::Connection;

use super::shopping::missing_copies;
use super::{DeckCard, DeckList};
use crate::model::{Board, Marketplace};

/// Prices of a deck on one marketplace. The maybeboard doesn't count, nor do cards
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
    market: Marketplace,
) -> rusqlite::Result<DeckPrice> {
    let mut price = DeckPrice::default();
    for (card, missing) in missing_copies(list, owned) {
        let quantity = f64::from(card.quantity);
        let unit = card.unit_price(market);
        // The deck's own may be of a kind `cheapest` leaves out.
        let cheapest = (cheapest(conn, &card.oracle_id, market)?.into_iter())
            .chain(unit)
            .reduce(f64::min);
        price.cheapest += quantity * cheapest.unwrap_or(0.);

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
pub(super) fn cheapest(
    conn: &Connection,
    oracle_id: &str,
    market: Marketplace,
) -> rusqlite::Result<Option<f64>> {
    let (nonfoil, foil) = market.columns();
    conn.prepare_cached(&format!(
        "SELECT min(min(ifnull({nonfoil}, {foil}), ifnull({foil}, {nonfoil}))) FROM cards
         WHERE oracle_id = ?1 AND is_default = 1 AND digital = 0 AND oversized = 0
           AND set_type != 'memorabilia'"
    ))?
    .query_row([oracle_id], |r| r.get(0))
}

pub(super) fn is_basic_land(card: &DeckCard) -> bool {
    (card.card.as_ref())
        .and_then(|c| c.type_line.as_deref())
        .is_some_and(|t| t.starts_with("Basic ") && super::is_land(Some(t)))
}
