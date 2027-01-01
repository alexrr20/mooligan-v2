//! Read API over the local catalog: full card details and printings, for
//! detail views. (Search lives in [`crate::search`].)

#[cfg(test)]
mod tests;

use rusqlite::{Connection, OptionalExtension, Row};

pub use crate::model::Prices;
use crate::model::{CardSummary, Finish, Foiling, format};

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("database error: {0}")]
    Db(#[from] rusqlite::Error),
    /// `cards.keywords` isn't a JSON array of strings (a corrupt catalog).
    #[error("invalid keywords for card {id}: {source}")]
    Keywords {
        id: String,
        source: serde_json::Error,
    },
}

/// Everything a card detail view shows about one printing.
#[derive(Debug, Clone, PartialEq)]
pub struct CardDetail {
    /// Scryfall printing id.
    pub id: String,
    pub oracle_id: Option<String>,
    pub name: String,
    pub layout: String,
    pub mana_cost: Option<String>,
    pub cmc: f64,
    pub type_line: Option<String>,
    pub oracle_text: Option<String>,
    pub power: Option<String>,
    pub toughness: Option<String>,
    pub loyalty: Option<String>,
    pub defense: Option<String>,
    /// Bitmask, see [`crate::model::color`].
    pub colors: u8,
    pub color_identity: u8,
    pub keywords: Vec<String>,
    pub set_code: String,
    pub set_name: String,
    pub collector_number: String,
    pub rarity: String,
    /// `YYYY-MM-DD`.
    pub released_at: String,
    pub artist: Option<String>,
    pub digital: bool,
    /// The finishes it's made in. Empty if that isn't known.
    pub finishes: Vec<Finish>,
    pub prices: Prices,
    /// One entry per format in [`format::ALL`], in that order.
    pub legalities: Vec<(&'static str, format::Status)>,
    /// On Commander's list of cards that raise a deck's bracket.
    pub game_changer: bool,
    /// What its foil looks like, if it's made in foil.
    pub foiling: Foiling,
    /// Front-face images (from `card_images`).
    pub images: ImageUris,
    /// Empty for single-faced cards.
    pub faces: Vec<CardFace>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ImageUris {
    pub small: Option<String>,
    pub normal: Option<String>,
    pub large: Option<String>,
    pub art_crop: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CardFace {
    pub name: String,
    pub mana_cost: Option<String>,
    pub type_line: Option<String>,
    pub oracle_text: Option<String>,
    pub power: Option<String>,
    pub toughness: Option<String>,
    pub loyalty: Option<String>,
    pub defense: Option<String>,
    pub colors: u8,
    /// Per-face images (transform/MDFC); `None` when faces share the card's.
    pub image_normal: Option<String>,
    pub image_large: Option<String>,
    pub image_art_crop: Option<String>,
}

const CARD_SQL: &str = "
SELECT c.id, c.oracle_id, c.name, c.layout, c.mana_cost, c.cmc, c.type_line,
       c.oracle_text, c.power, c.toughness, c.loyalty, c.defense,
       c.colors, c.color_identity, c.keywords,
       c.set_code, c.set_name, c.collector_number, c.rarity, c.released_at,
       c.artist, c.digital, c.usd, c.usd_foil, c.eur, c.eur_foil, c.tix,
       c.legal_formats, c.banned_formats, c.restricted_formats,
       i.small, i.normal, i.large, i.art_crop, c.game_changer, c.finishes,
       c.promo_types
FROM cards c
LEFT JOIN card_images i ON i.card_id = c.id
WHERE c.id = ?1";

const FACES_SQL: &str = "
SELECT name, mana_cost, type_line, oracle_text, power, toughness, loyalty,
       defense, colors, image_normal, image_large, image_art_crop
FROM card_faces
WHERE card_id = ?1
ORDER BY face_index";

/// [`CardSummary`] columns, over `cards c LEFT JOIN card_images i`; read
/// them with [`summary_row`].
pub(crate) const SUMMARY_COLUMNS: &str = "\
c.id, c.oracle_id, c.name, c.mana_cost, c.type_line, c.set_code, \
c.collector_number, c.rarity, c.set_name, c.released_at, \
c.usd, c.usd_foil, c.eur, c.eur_foil, c.tix, i.normal, c.game_changer, c.promo_types";

/// Number of [`SUMMARY_COLUMNS`].
pub(crate) const SUMMARY_LEN: usize = 18;

/// A row selecting [`SUMMARY_COLUMNS`] first.
pub(crate) fn summary_row(r: &Row) -> rusqlite::Result<CardSummary> {
    let (set_code, released_at): (String, String) = (r.get(5)?, r.get(9)?);
    Ok(CardSummary {
        foiling: Foiling::of_printing(&set_code, &released_at, r.get_ref(17)?.as_str()?),
        id: r.get(0)?,
        oracle_id: r.get(1)?,
        name: r.get(2)?,
        mana_cost: r.get(3)?,
        type_line: r.get(4)?,
        set_code,
        collector_number: r.get(6)?,
        rarity: r.get(7)?,
        set_name: r.get(8)?,
        released_at,
        prices: Prices {
            usd: r.get(10)?,
            usd_foil: r.get(11)?,
            eur: r.get(12)?,
            eur_foil: r.get(13)?,
            tix: r.get(14)?,
        },
        image_normal: r.get(15)?,
        game_changer: r.get(16)?,
    })
}

/// Follows `SELECT` [`SUMMARY_COLUMNS`] in [`printings`]. Newest first; on
/// the same date paper before digital; then by set and collector number,
/// numerically (`"9"` < `"10"`), then as text (`"10"` < `"10a"` < `"10★"`).
const PRINTINGS_TAIL: &str = "
FROM cards c
LEFT JOIN card_images i ON i.card_id = c.id
WHERE c.oracle_id = ?1
ORDER BY c.released_at DESC, c.digital, c.set_code,
         CAST(c.collector_number AS INTEGER), c.collector_number";

/// Full details of one printing, or `None` if `id` isn't in the catalog.
pub fn card(conn: &Connection, id: &str) -> Result<Option<CardDetail>, Error> {
    let Some((mut detail, keywords)) = conn
        .prepare_cached(CARD_SQL)?
        .query_row([id], card_row)
        .optional()?
    else {
        return Ok(None);
    };
    detail.keywords = serde_json::from_str(&keywords).map_err(|source| Error::Keywords {
        id: detail.id.clone(),
        source,
    })?;
    detail.faces = conn
        .prepare_cached(FACES_SQL)?
        .query_map([id], face_row)?
        .collect::<Result<_, _>>()?;
    Ok(Some(detail))
}

/// Every printing of an Oracle card, newest first (paper before digital on
/// the same date).
pub fn printings(conn: &Connection, oracle_id: &str) -> Result<Vec<CardSummary>, Error> {
    let sql = format!("SELECT {SUMMARY_COLUMNS}{PRINTINGS_TAIL}");
    let mut stmt = conn.prepare_cached(&sql)?;
    let rows = stmt.query_map([oracle_id], summary_row)?;
    Ok(rows.collect::<Result<_, _>>()?)
}

/// A [`CARD_SQL`] row, with `keywords` and `faces` left empty and the raw
/// keywords JSON returned alongside (decoded by the caller, whose error type
/// can carry a JSON error).
fn card_row(r: &Row) -> rusqlite::Result<(CardDetail, String)> {
    let legal: u32 = r.get(27)?;
    let banned: u32 = r.get(28)?;
    let restricted: u32 = r.get(29)?;
    let legalities = format::ALL
        .iter()
        .enumerate()
        .map(|(i, &f)| (f, format::status(1 << i, legal, banned, restricted)))
        .collect();
    let (set_code, released_at): (String, String) = (r.get(15)?, r.get(19)?);
    let detail = CardDetail {
        foiling: Foiling::of_printing(&set_code, &released_at, r.get_ref(36)?.as_str()?),
        id: r.get(0)?,
        oracle_id: r.get(1)?,
        name: r.get(2)?,
        layout: r.get(3)?,
        mana_cost: r.get(4)?,
        cmc: r.get(5)?,
        type_line: r.get(6)?,
        oracle_text: r.get(7)?,
        power: r.get(8)?,
        toughness: r.get(9)?,
        loyalty: r.get(10)?,
        defense: r.get(11)?,
        colors: r.get(12)?,
        color_identity: r.get(13)?,
        keywords: Vec::new(),
        set_code,
        set_name: r.get(16)?,
        collector_number: r.get(17)?,
        rarity: r.get(18)?,
        released_at,
        artist: r.get(20)?,
        digital: r.get(21)?,
        finishes: Finish::list(&r.get::<_, String>(35)?),
        prices: Prices {
            usd: r.get(22)?,
            usd_foil: r.get(23)?,
            eur: r.get(24)?,
            eur_foil: r.get(25)?,
            tix: r.get(26)?,
        },
        legalities,
        images: ImageUris {
            small: r.get(30)?,
            normal: r.get(31)?,
            large: r.get(32)?,
            art_crop: r.get(33)?,
        },
        game_changer: r.get(34)?,
        faces: Vec::new(),
    };
    Ok((detail, r.get(14)?))
}

fn face_row(r: &Row) -> rusqlite::Result<CardFace> {
    Ok(CardFace {
        name: r.get(0)?,
        mana_cost: r.get(1)?,
        type_line: r.get(2)?,
        oracle_text: r.get(3)?,
        power: r.get(4)?,
        toughness: r.get(5)?,
        loyalty: r.get(6)?,
        defense: r.get(7)?,
        colors: r.get(8)?,
        image_normal: r.get(9)?,
        image_large: r.get(10)?,
        image_art_crop: r.get(11)?,
    })
}
