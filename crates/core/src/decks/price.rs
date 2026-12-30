//! What a deck costs, and what it could cost.

use std::collections::HashMap;

use rusqlite::Connection;

use super::shopping::missing_copies;
use super::{DeckCard, DeckList};
use crate::model::{Board, Finish, Marketplace};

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

/// SQL for the printings of the card `?1` that count for its lowest price. As
/// in a search, other languages don't, nor does what can't be played with:
/// digital and oversized cards, and memorabilia like the World Championship
/// decks.
const PLAYABLE: &str = "oracle_id = ?1 AND is_default = 1 AND digital = 0 AND oversized = 0
           AND set_type != 'memorabilia'";

/// The lowest price of a card, in any playable printing and finish.
pub(crate) fn cheapest(
    conn: &Connection,
    oracle_id: &str,
    market: Marketplace,
) -> rusqlite::Result<Option<f64>> {
    let (nonfoil, foil) = market.columns();
    conn.prepare_cached(&format!(
        "SELECT min(min(ifnull({nonfoil}, {foil}), ifnull({foil}, {nonfoil}))) FROM cards
         WHERE {PLAYABLE}"
    ))?
    .query_row([oracle_id], |r| r.get(0))
}

/// A printing in a finish, and what a copy costs.
pub(super) struct Offer {
    pub card_id: String,
    pub finish: Finish,
    pub price: f64,
}

/// What [`cheapest`] is the price of. Among those that cost the same, nonfoil
/// ones come first, then the newest.
pub(super) fn cheapest_printing(
    conn: &Connection,
    oracle_id: &str,
    market: Marketplace,
) -> rusqlite::Result<Option<Offer>> {
    let (nonfoil, foil) = market.columns();
    let mut stmt = conn.prepare_cached(&format!(
        "SELECT id, finishes, {nonfoil}, {foil} FROM cards WHERE {PLAYABLE}
         ORDER BY released_at DESC, id"
    ))?;
    let mut rows = stmt.query([oracle_id])?;
    let mut best: Option<Offer> = None;
    while let Some(row) = rows.next()? {
        let finishes = Finish::list(&row.get::<_, String>(1)?);
        // Etched copies have the foil price.
        let shiny = if finishes.contains(&Finish::Etched) && !finishes.contains(&Finish::Foil) {
            Finish::Etched
        } else {
            Finish::Foil
        };
        for (finish, price) in [(Finish::Nonfoil, row.get(2)?), (shiny, row.get(3)?)] {
            let Some(price) = price else { continue };
            let better = best.as_ref().is_none_or(|b: &Offer| {
                price < b.price
                    || (price == b.price
                        && finish == Finish::Nonfoil
                        && b.finish != Finish::Nonfoil)
            });
            if better && super::comes_in(&finishes, finish) {
                best = Some(Offer {
                    card_id: row.get(0)?,
                    finish,
                    price,
                });
            }
        }
    }
    Ok(best)
}

pub(super) fn is_basic_land(card: &DeckCard) -> bool {
    (card.card.as_ref())
        .and_then(|c| c.type_line.as_deref())
        .is_some_and(|t| t.starts_with("Basic ") && super::is_land(Some(t)))
}
