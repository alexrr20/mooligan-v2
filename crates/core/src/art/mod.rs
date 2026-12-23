//! Card art on its own, which users pick for their profile's pictures (kept
//! with their account, see [`crate::friends`]) and for their decks' banners.
//!
//! Every function takes a user connection ([`crate::db::open_user`]).

#[cfg(test)]
mod tests;

use rusqlite::{Connection, OptionalExtension, Row, params};

use crate::search;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("database error: {0}")]
    Db(#[from] rusqlite::Error),
    #[error(transparent)]
    Search(#[from] search::Error),
}

/// The art of a printing (of its front face).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Art {
    /// Scryfall printing id.
    pub card_id: String,
    /// The card's name.
    pub name: String,
    /// Scryfall asks for the artist to be named where the art alone is shown.
    pub artist: Option<String>,
    /// `art_crop` URL.
    pub url: String,
}

/// [`Art`]'s columns, over `cards c JOIN card_images i`; read them with
/// [`art_row`].
const ART_COLUMNS: &str = "c.id, c.name, c.artist, i.art_crop";

fn art_row(r: &Row) -> rusqlite::Result<Art> {
    Ok(Art {
        card_id: r.get(0)?,
        name: r.get(1)?,
        artist: r.get(2)?,
        url: r.get(3)?,
    })
}

/// The art of a printing, if the catalog has it.
pub fn get(conn: &Connection, card_id: &str) -> rusqlite::Result<Option<Art>> {
    conn.prepare_cached(&format!(
        "SELECT {ART_COLUMNS} FROM cards c JOIN card_images i ON i.card_id = c.id
         WHERE c.id = ?1 AND i.art_crop IS NOT NULL"
    ))?
    .query_row([card_id], art_row)
    .optional()
}

/// Art to pick from: what matches `query` (search syntax), each illustration
/// once. A blank query suggests the art of the cards of `deck`, or without one
/// of all the user's own, in the collection and in decks, the most valuable
/// first.
pub fn find(
    conn: &Connection,
    query: &str,
    deck: Option<&str>,
    limit: usize,
) -> Result<Vec<Art>, Error> {
    if query.trim().is_empty() {
        return Ok(own_art(conn, deck, limit)?);
    }
    let cards = search::search_art(conn, query, limit)?;
    let mut found = Vec::with_capacity(cards.len());
    for card in cards {
        found.extend(get(conn, &card.id)?);
    }
    Ok(found)
}

fn own_art(conn: &Connection, deck: Option<&str>, limit: usize) -> rusqlite::Result<Vec<Art>> {
    // With a single max(), SQLite takes the other columns from its row.
    conn.prepare_cached(&format!(
        "SELECT {ART_COLUMNS}, max(coalesce(c.usd, c.usd_foil, 0)) AS value
         FROM cards c JOIN card_images i ON i.card_id = c.id
         WHERE i.art_crop IS NOT NULL AND c.id IN (
             SELECT card_id FROM collection_cards WHERE deleted_at IS NULL AND ?2 IS NULL
             UNION
             SELECT dc.card_id FROM deck_cards dc
             JOIN decks d ON d.id = dc.deck_id AND d.deleted_at IS NULL
             WHERE dc.deleted_at IS NULL AND (?2 IS NULL OR dc.deck_id = ?2))
         GROUP BY coalesce(c.illustration_id, c.id)
         ORDER BY value DESC, c.name_folded, c.id LIMIT ?1"
    ))?
    .query_map(
        params![i64::try_from(limit).unwrap_or(i64::MAX), deck],
        art_row,
    )?
    .collect()
}
