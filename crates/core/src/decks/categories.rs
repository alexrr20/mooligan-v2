//! Categories: what each card is in a deck for, in the user's own words
//! ("Ramp", "Removal"). A card can have several.
//!
//! They belong to the card, whatever its printings, finishes and boards, and
//! only in this deck. A deck's categories are those its cards have: one is made
//! by giving it to a card, and is gone with the last card that has it. Those of
//! a card that leaves the deck are kept for when it comes back.
//!
//! A deck spells each category one way, as far as it can: the same one can come
//! from two devices in two spellings. So they're compared by [`category::key`].
//! [`super::arrange`] groups by them.

use std::collections::{BTreeMap, HashMap};

use rusqlite::{Connection, OptionalExtension as _, params};

use super::{DeckCard, Error, live_deck, touch_deck};
use crate::category;
use crate::decklist::ResolvedEntry;
use crate::sync::protocol::MAX_CARD_CATEGORIES;

/// How many of the user's own [`suggestions`] has.
const SUGGESTED: usize = 12;

/// Those of a deck's cards, in order.
pub fn of_deck(cards: &[DeckCard]) -> Vec<String> {
    category::tidy_all(cards.iter().flat_map(|c| &c.categories).cloned())
}

/// Give a card all of these categories and no others. Returns them as they're
/// kept: in order, and spelled as the deck does.
pub fn set(
    conn: &Connection,
    deck_id: &str,
    oracle_id: &str,
    names: &[String],
) -> Result<Vec<String>, Error> {
    edit(conn, deck_id, oracle_id, names, |_, names| names)
}

/// Give a card these categories too. Returns all it has now.
pub fn add(
    conn: &Connection,
    deck_id: &str,
    oracle_id: &str,
    names: &[String],
) -> Result<Vec<String>, Error> {
    edit(conn, deck_id, oracle_id, names, |mut had, names| {
        had.extend(names);
        had
    })
}

/// Take categories from a card. Returns what it has left.
pub fn remove(
    conn: &Connection,
    deck_id: &str,
    oracle_id: &str,
    names: &[String],
) -> Result<Vec<String>, Error> {
    edit(conn, deck_id, oracle_id, names, |mut had, names| {
        // By key: cards edited on two devices can differ in spelling.
        had.retain(|has| !names.iter().any(|n| category::key(n) == category::key(has)));
        had
    })
}

/// Change a card's categories to what `change` makes of those it has and
/// `names`, which it gets spelled as the deck does.
fn edit(
    conn: &Connection,
    deck_id: &str,
    oracle_id: &str,
    names: &[String],
    change: impl FnOnce(Vec<String>, Vec<String>) -> Vec<String>,
) -> Result<Vec<String>, Error> {
    let tx = conn.unchecked_transaction()?;
    live_deck(&tx, deck_id)?;
    let spelled = spelling(&tx, deck_id)?;
    let names = (names.iter())
        .map(|name| {
            let name = category::name(name).ok_or(Error::BlankCategory)?;
            Ok(spelled.get(&category::key(&name)).cloned().unwrap_or(name))
        })
        .collect::<Result<Vec<_>, Error>>()?;
    let has = of_card(&tx, deck_id, oracle_id)?;
    let names = category::tidy_all(change(has, names));
    if names.len() > MAX_CARD_CATEGORIES {
        return Err(Error::TooManyCategories);
    }
    if write(&tx, deck_id, oracle_id, &names)? {
        touch_deck(&tx, deck_id)?;
    }
    tx.commit()?;
    Ok(names)
}

/// Call a category something else on every card that has it. With the name of
/// another one, they become one.
pub fn rename(conn: &Connection, deck_id: &str, from: &str, to: &str) -> Result<(), Error> {
    let to = category::name(to).ok_or(Error::BlankCategory)?;
    replace(conn, deck_id, from, Some(to))
}

/// Take a category from every card that has it. The cards stay.
pub fn delete(conn: &Connection, deck_id: &str, name: &str) -> Result<(), Error> {
    replace(conn, deck_id, name, None)
}

/// Put `to` in the place of the category `from`, also on the cards that aren't
/// in the deck now: it shouldn't come back with them.
fn replace(conn: &Connection, deck_id: &str, from: &str, to: Option<String>) -> Result<(), Error> {
    let tx = conn.unchecked_transaction()?;
    live_deck(&tx, deck_id)?;
    let from = category::key(from);
    let to = match to {
        // Only its own spelling changes.
        Some(to) if category::key(&to) == from => Some(to),
        Some(to) => {
            let spelled = spelling(&tx, deck_id)?.remove(&category::key(&to));
            Some(spelled.unwrap_or(to))
        }
        None => None,
    };
    let mut changed = false;
    for (oracle_id, names) in by_card(&tx, deck_id)? {
        let names = (names.into_iter())
            .filter_map(|name| match category::key(&name) == from {
                true => to.clone(),
                false => Some(name),
            })
            .collect::<Vec<_>>();
        changed |= write(&tx, deck_id, &oracle_id, &category::tidy(names))?;
    }
    if changed {
        touch_deck(&tx, deck_id)?;
    }
    tx.commit()?;
    Ok(())
}

/// Categories to offer for a card of the deck, besides those the deck has:
/// first the ones of the user's other decks, those in most of them first, then
/// the [usual ones](category::USUAL).
pub fn suggestions(conn: &Connection, deck_id: &str) -> Result<Vec<String>, Error> {
    let mut here = Vec::new();
    // By key: the spelling to show, and the decks it's in.
    let mut others: BTreeMap<String, (String, Vec<String>)> = BTreeMap::new();
    let mut stmt = conn.prepare_cached(
        "SELECT dc.deck_id, dc.categories FROM deck_categories dc
         JOIN decks d ON d.id = dc.deck_id AND d.deleted_at IS NULL
         ORDER BY d.updated_at DESC, d.id",
    )?;
    let mut rows = stmt.query([])?;
    while let Some(r) = rows.next()? {
        let deck: String = r.get(0)?;
        for name in parse(&r.get::<_, String>(1)?) {
            let key = category::key(&name);
            if deck == deck_id {
                here.push(key);
                continue;
            }
            let (_, decks) = others.entry(key).or_insert((name, Vec::new()));
            if decks.last() != Some(&deck) {
                decks.push(deck.clone());
            }
        }
    }
    let mut others: Vec<(String, usize)> = (others.into_values())
        .map(|(name, decks)| (name, decks.len()))
        .collect();
    others.sort_by_key(|(_, decks)| std::cmp::Reverse(*decks));

    let mut suggestions = Vec::new();
    let own = others.into_iter().map(|(name, _)| name).take(SUGGESTED);
    for name in own.chain(category::USUAL.map(String::from)) {
        let key = category::key(&name);
        if !here.contains(&key) {
            here.push(key);
            suggestions.push(name);
        }
    }
    Ok(suggestions)
}

/// The categories of every card that has any, by Oracle id, also of cards that
/// aren't in the deck now.
pub(super) fn by_card(
    conn: &Connection,
    deck_id: &str,
) -> rusqlite::Result<HashMap<String, Vec<String>>> {
    conn.prepare_cached("SELECT oracle_id, categories FROM deck_categories WHERE deck_id = ?1")?
        .query_map([deck_id], |r| {
            Ok((r.get(0)?, parse(&r.get::<_, String>(1)?)))
        })?
        .collect()
}

fn of_card(conn: &Connection, deck_id: &str, oracle_id: &str) -> rusqlite::Result<Vec<String>> {
    let names: Option<String> = conn
        .prepare_cached(
            "SELECT categories FROM deck_categories WHERE deck_id = ?1 AND oracle_id = ?2",
        )?
        .query_row([deck_id, oracle_id], |r| r.get(0))
        .optional()?;
    Ok(names.map(|names| parse(&names)).unwrap_or_default())
}

/// How the deck spells its categories, by [`category::key`].
fn spelling(conn: &Connection, deck_id: &str) -> rusqlite::Result<HashMap<String, String>> {
    let cards = by_card(conn, deck_id)?;
    Ok(cards
        .into_values()
        .flatten()
        .map(|name| (category::key(&name), name))
        .collect())
}

/// Replace a card's categories, as they're given: [`category::tidy`] is up to
/// the caller. Doesn't touch the deck; returns whether anything changed so the
/// caller can, once.
pub(crate) fn write(
    conn: &Connection,
    deck_id: &str,
    oracle_id: &str,
    names: &[String],
) -> rusqlite::Result<bool> {
    let changed = if names.is_empty() {
        conn.prepare_cached("DELETE FROM deck_categories WHERE deck_id = ?1 AND oracle_id = ?2")?
            .execute([deck_id, oracle_id])?
    } else {
        conn.prepare_cached(
            "INSERT INTO deck_categories (deck_id, oracle_id, categories) VALUES (?1, ?2, ?3)
             ON CONFLICT (deck_id, oracle_id) DO UPDATE SET categories = ?3
             WHERE categories <> ?3",
        )?
        .execute(params![deck_id, oracle_id, to_json(names)])?
    };
    Ok(changed > 0)
}

/// The value of a `categories` column.
pub(crate) fn to_json(names: &[String]) -> String {
    serde_json::Value::from(names).to_string()
}

/// A `categories` column. One that can't be read has none.
pub(crate) fn parse(json: &str) -> Vec<String> {
    serde_json::from_str(json).unwrap_or_default()
}

/// The categories a text list gives its cards, by Oracle id. Cards without any
/// are left out.
pub(super) fn listed(
    conn: &Connection,
    entries: &[ResolvedEntry],
) -> rusqlite::Result<BTreeMap<String, Vec<String>>> {
    // By key, for one spelling. The first one in the list stays.
    let mut spelled: HashMap<String, String> = HashMap::new();
    let mut cards: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for e in entries.iter().filter(|e| e.entry.quantity > 0) {
        for name in &e.entry.categories {
            if is_its_type(conn, &e.card_id, name)? {
                continue;
            }
            let name = spelled.entry(category::key(name)).or_insert(name.clone());
            (cards.entry(e.oracle_id.clone()).or_default()).push(name.clone());
        }
    }
    for names in cards.values_mut() {
        *names = category::tidy(std::mem::take(names));
    }
    Ok(cards)
}

/// Whether a category only says what type of card it is. Archidekt puts every
/// card in one of those unless told otherwise.
fn is_its_type(conn: &Connection, card_id: &str, name: &str) -> rusqlite::Result<bool> {
    const TYPES: [&str; 8] = [
        "artifact",
        "battle",
        "creature",
        "enchantment",
        "instant",
        "land",
        "planeswalker",
        "sorcery",
    ];
    let name = category::key(name);
    if !TYPES.contains(&name.as_str()) {
        return Ok(false);
    }
    let types: Option<String> = conn
        .prepare_cached("SELECT type_line FROM cards WHERE id = ?1")?
        .query_row([card_id], |r| r.get(0))
        .optional()?
        .flatten();
    let types = types.unwrap_or_default().to_lowercase();
    Ok(types.split_whitespace().any(|word| word == name))
}
