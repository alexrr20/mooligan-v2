//! What moved lately among the user's own cards.

use rusqlite::Connection;

use super::decode;
use crate::cards::{SUMMARY_COLUMNS, summary_row};
use crate::model::{CardSummary, Finish, Marketplace};

/// Smaller changes are noise, on cheap and on expensive cards.
const MIN_CENTS: u32 = 25;
const MIN_FRACTION: f64 = 0.05;

/// How the price of one printing changed.
#[derive(Debug, Clone, PartialEq)]
pub struct Change {
    pub card: CardSummary,
    pub finish: Finish,
    pub from: f64,
    pub to: f64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Changes {
    /// The last day with prices (days since 1970-01-01). The history is only
    /// as recent as its last import.
    pub until: i32,
    /// Biggest first, in money, up or down.
    pub cards: Vec<Change>,
}

/// The `limit` biggest price changes on a marketplace over the last `days`
/// days of the price history, among the cards in the collection and in decks (maybeboards don't
/// count). `None` without any history of them.
///
/// Needs a connection from [`crate::db::open_user`].
pub fn changes(
    conn: &Connection,
    market: Marketplace,
    days: i32,
    limit: usize,
) -> rusqlite::Result<Option<Changes>> {
    let series: Vec<(String, Finish, i32, Vec<Option<u32>>)> = conn
        .prepare_cached(
            "WITH mine (card_id, finish) AS (
                 SELECT card_id, finish FROM collection_cards WHERE deleted_at IS NULL
                 UNION
                 SELECT dc.card_id, dc.finish
                 FROM deck_cards dc JOIN decks d ON d.id = dc.deck_id
                 WHERE dc.deleted_at IS NULL AND d.deleted_at IS NULL AND dc.board != 'maybe'
             )
             SELECT p.card_id, p.finish, p.first_day, p.prices
             FROM mine JOIN price_history p
               ON p.card_id = mine.card_id AND p.currency = ?1 AND p.finish = mine.finish",
        )?
        .query_map([market.currency().as_str()], |r| {
            let finish = Finish::from_key(&r.get::<_, String>(1)?).unwrap_or_default();
            Ok((
                r.get(0)?,
                finish,
                r.get(2)?,
                decode(&r.get::<_, Vec<u8>>(3)?),
            ))
        })?
        .collect::<rusqlite::Result<_>>()?;

    let last_day = |first: i32, prices: &[Option<u32>]| {
        Some(first + prices.iter().rposition(Option::is_some)? as i32)
    };
    let Some(until) = series
        .iter()
        .filter_map(|(_, _, first, prices)| last_day(*first, prices))
        .max()
    else {
        return Ok(None);
    };

    // The last price in the week up to `day`, as not every day has one.
    let price_at = |first: i32, prices: &[Option<u32>], day: i32| {
        (day - 6..=day)
            .rev()
            .filter_map(|d| usize::try_from(d - first).ok())
            .find_map(|i| *prices.get(i)?)
    };
    let mut moved: Vec<(String, Finish, u32, u32)> = series
        .into_iter()
        .filter_map(|(id, finish, first, prices)| {
            let from = price_at(first, &prices, until - days)?;
            let to = price_at(first, &prices, until)?;
            let change = from.abs_diff(to);
            (change >= MIN_CENTS && f64::from(change) >= f64::from(from) * MIN_FRACTION)
                .then_some((id, finish, from, to))
        })
        .collect();
    moved.sort_by(|a, b| {
        let change = |m: &(String, Finish, u32, u32)| m.2.abs_diff(m.3);
        change(b).cmp(&change(a)).then_with(|| a.0.cmp(&b.0))
    });

    let mut summary = conn.prepare_cached(&format!(
        "SELECT {SUMMARY_COLUMNS}
         FROM cards c LEFT JOIN card_images i ON i.card_id = c.id
         WHERE c.id = ?1"
    ))?;
    let mut cards = Vec::new();
    for (id, finish, from, to) in moved {
        if cards.len() == limit {
            break;
        }
        // Gone from the catalog, but not from the history.
        let Some(card) = summary.query_map([&id], summary_row)?.next().transpose()? else {
            continue;
        };
        cards.push(Change {
            card,
            finish,
            from: f64::from(from) / 100.,
            to: f64::from(to) / 100.,
        });
    }
    Ok(Some(Changes { until, cards }))
}

#[cfg(test)]
mod tests {
    use rusqlite::params;

    use super::*;
    use crate::collection::{self, Slot};
    use crate::model::Board;
    use crate::prices::encode;
    use crate::sync::testkit::card_id;
    use crate::{db, decks};
    use Marketplace::{Cardmarket, TcgPlayer};

    const TODAY: i32 = 20_000;

    fn conn() -> Connection {
        let conn = db::open_user_in_memory().unwrap();
        for i in 0..8 {
            conn.execute(
                "INSERT INTO cards (id, oracle_id, name, name_folded, lang, layout, set_code,
                                    set_name, collector_number, rarity, released_at, finishes)
                 VALUES (?1, ?1, ?2, ?2, 'en', 'normal', 's', 'S', '1', 'rare', '2020-01-01',
                         '[\"nonfoil\",\"foil\"]')",
                params![card_id(i), format!("card {i}")],
            )
            .unwrap();
        }
        conn
    }

    /// The USD prices in cents of a card on the days up to and including
    /// `last`; 0 for none.
    fn history(conn: &Connection, i: usize, finish: &str, last: i32, cents: &[u32]) {
        let days: Vec<_> = cents.iter().map(|c| (*c > 0).then_some(*c)).collect();
        let first = last + 1 - days.len() as i32;
        conn.execute(
            "INSERT INTO price_history VALUES (?1, 'usd', ?2, ?3, ?4)",
            params![card_id(i), finish, first, encode(&days)],
        )
        .unwrap();
    }

    fn own(conn: &Connection, i: usize, finish: Finish) {
        let slot = Slot {
            finish,
            ..Slot::new(card_id(i))
        };
        collection::add(conn, &slot, 1).unwrap();
    }

    fn names(changes: &Changes) -> Vec<(&str, f64, f64)> {
        let row = |c| -> (&str, f64, f64) {
            let c: &Change = c;
            (&c.card.name, c.from, c.to)
        };
        changes.cards.iter().map(row).collect()
    }

    #[test]
    fn biggest_first_among_my_cards() {
        let conn = conn();
        assert_eq!(changes(&conn, TcgPlayer, 3, 9).unwrap(), None);

        history(&conn, 0, "nonfoil", TODAY, &[100, 0, 0, 200]);
        history(&conn, 0, "foil", TODAY, &[100, 100, 100, 9000]);
        own(&conn, 0, Finish::Nonfoil);
        // Down, in a deck, and with gaps on both days.
        history(&conn, 1, "nonfoil", TODAY - 1, &[900, 0, 0, 500]);
        let deck = decks::create_deck(&conn, "d", None).unwrap().id;
        decks::add_card(&conn, &deck, &decks::Slot::new(Board::Main, card_id(1)), 4).unwrap();
        // Foil.
        history(&conn, 2, "foil", TODAY, &[300, 300, 300, 330]);
        own(&conn, 2, Finish::Foil);
        // Not mine, only considered, or in a deleted deck.
        history(&conn, 3, "nonfoil", TODAY + 9, &[100, 100, 100, 9000]);
        history(&conn, 4, "nonfoil", TODAY, &[100, 100, 100, 9000]);
        decks::add_card(&conn, &deck, &decks::Slot::new(Board::Maybe, card_id(4)), 1).unwrap();
        let gone = decks::create_deck(&conn, "gone", None).unwrap().id;
        decks::add_card(&conn, &gone, &decks::Slot::new(Board::Main, card_id(4)), 1).unwrap();
        decks::delete_deck(&conn, &gone).unwrap();
        // A few cents, a few percent, and no price back then.
        history(&conn, 5, "nonfoil", TODAY, &[10, 10, 10, 30]);
        history(&conn, 6, "nonfoil", TODAY, &[9000, 9000, 9000, 9100]);
        history(&conn, 7, "nonfoil", TODAY, &[500]);
        for i in 5..8 {
            own(&conn, i, Finish::Nonfoil);
        }

        let all = changes(&conn, TcgPlayer, 3, 9).unwrap().unwrap();
        assert_eq!(all.until, TODAY);
        assert_eq!(
            names(&all),
            [("card 1", 9., 5.), ("card 0", 1., 2.), ("card 2", 3., 3.3)]
        );
        assert_eq!(all.cards[2].finish, Finish::Foil);
        assert_eq!(changes(&conn, Cardmarket, 3, 9).unwrap(), None);
        let one = changes(&conn, TcgPlayer, 3, 1).unwrap().unwrap();
        assert_eq!(names(&one), [("card 1", 9., 5.)]);
    }

    #[test]
    fn cards_gone_from_the_catalog_are_left_out() {
        let conn = conn();
        for i in 0..2 {
            history(&conn, i, "nonfoil", TODAY, &[100, 200 + i as u32]);
            own(&conn, i, Finish::Nonfoil);
        }
        conn.execute("DELETE FROM cards WHERE id = ?1", [card_id(1)])
            .unwrap();
        let all = changes(&conn, TcgPlayer, 1, 1).unwrap().unwrap();
        assert_eq!(names(&all), [("card 0", 1., 2.)]);
    }
}
