//! What a deck needs besides its cards: the tokens they make, and the
//! emblems, dungeons and markers (the monarch, energy, …) they use.
//!
//! From the related cards Scryfall lists for each printing, which the import
//! keeps in the catalog's `card_tokens`.

use std::collections::HashMap;

use rusqlite::Connection;

use super::Error;
use crate::cards::{SUMMARY_COLUMNS, summary_row};
use crate::collection;
use crate::model::{Board, CardSummary, text};

#[derive(Debug, Clone, PartialEq)]
pub struct Token {
    /// A printing of it: the one that goes with the deck's printings, the
    /// newest if there are several.
    pub card: CardSummary,
    /// Not a token but an emblem, a dungeon or something to keep track with.
    pub marker: bool,
    /// Names of the cards that make or use it, sorted.
    pub sources: Vec<String>,
    /// Copies in the collection, of any printing.
    pub owned: u32,
}

/// The tokens for the cards of a deck, then the markers, each sorted by name.
/// The maybeboard doesn't count. `None` if the catalog was imported before
/// tokens were kept.
pub fn tokens(conn: &Connection, deck_id: &str) -> Result<Option<Vec<Token>>, Error> {
    let list = super::deck(conn, deck_id)?.ok_or_else(|| Error::NotFound(deck_id.to_string()))?;
    let known: bool = conn.query_row("SELECT EXISTS (SELECT 1 FROM card_tokens)", [], |r| {
        r.get(0)
    })?;
    if !known {
        return Ok(None);
    }
    let cards = || list.cards.iter().filter(|c| c.board != Board::Maybe);

    // Not every printing has them listed, so this looks at all of a card's.
    let oracle_ids = json_array(cards().map(|c| c.oracle_id.as_str()));
    let mut printings: HashMap<String, Vec<Printing>> = HashMap::new();
    let mut stmt = conn.prepare_cached(
        "SELECT c.oracle_id, c.id, t.token_id FROM cards c JOIN card_tokens t ON t.card_id = c.id
         WHERE c.oracle_id IN (SELECT value FROM json_each(?1))
         ORDER BY c.released_at DESC, c.id",
    )?;
    let mut rows = stmt.query([oracle_ids])?;
    while let Some(r) = rows.next()? {
        let (id, token): (String, String) = (r.get(1)?, r.get(2)?);
        let printings = printings.entry(r.get(0)?).or_default();
        match printings.last_mut() {
            Some(p) if p.id == id => p.tokens.push(token),
            _ => printings.push(Printing {
                id,
                tokens: vec![token],
            }),
        }
    }

    // Token printing → names of the cards it's for.
    let mut sources: HashMap<&str, Vec<&str>> = HashMap::new();
    for card in cards() {
        let Some(printings) = printings.get(&card.oracle_id) else {
            continue;
        };
        let printing = (printings.iter())
            .find(|p| p.id == card.card_id)
            .unwrap_or(&printings[0]);
        let name = card.card.as_ref().map_or("", |c| c.name.as_str());
        for token in &printing.tokens {
            sources.entry(token).or_default().push(name);
        }
    }

    // One entry per token, whichever printings of it the cards go with.
    let mut tokens: Vec<Token> = Vec::new();
    let mut index: HashMap<String, usize> = HashMap::new();
    let mut stmt = conn.prepare_cached(&format!(
        "SELECT {SUMMARY_COLUMNS} FROM cards c LEFT JOIN card_images i ON i.card_id = c.id
         WHERE c.id IN (SELECT value FROM json_each(?1))
         ORDER BY c.released_at DESC, c.id"
    ))?;
    let ids = json_array(sources.keys().copied());
    for card in stmt.query_map([ids], summary_row)? {
        let card = card?;
        let names = sources.get(card.id.as_str()).into_iter().flatten();
        let names = names.map(|name| name.to_string());
        let oracle_id = card.oracle_id.clone().unwrap_or_else(|| card.id.clone());
        let ix = *index.entry(oracle_id).or_insert_with(|| {
            tokens.push(Token {
                marker: !is_token(card.type_line.as_deref()),
                card: card.clone(),
                sources: Vec::new(),
                owned: 0,
            });
            tokens.len() - 1
        });
        tokens[ix].sources.extend(names);
    }
    let oracle_ids: Vec<&str> = index.keys().map(String::as_str).collect();
    let owned = collection::owned_counts(conn, &oracle_ids).map_err(|e| match e {
        collection::Error::Db(e) => Error::Db(e),
        e => unreachable!("counting copies: {e}"),
    })?;
    for (oracle_id, copies) in owned {
        tokens[index[&oracle_id]].owned = copies;
    }
    for token in &mut tokens {
        token.sources.sort_by_cached_key(|name| text::fold(name));
        token.sources.dedup();
    }
    tokens.sort_by_cached_key(|t| (t.marker, text::fold(&t.card.name), t.card.type_line.clone()));
    Ok(Some(tokens))
}

/// A printing of one of the deck's cards.
struct Printing {
    id: String,
    /// The token printings that go with it.
    tokens: Vec<String>,
}

fn is_token(type_line: Option<&str>) -> bool {
    type_line.is_some_and(|t| t.split_whitespace().next() == Some("Token"))
}

/// One bound JSON array rather than a variable number of placeholders.
fn json_array<'a>(values: impl Iterator<Item = &'a str>) -> String {
    serde_json::Value::from(values.collect::<Vec<_>>()).to_string()
}

#[cfg(test)]
mod tests {
    use rusqlite::params;

    use super::super::tests::catalog;
    use super::super::{Slot, add_card, create_deck};
    use super::*;
    use crate::collection;

    /// A printing of the token `oracle_id`, listed for the printings `of`.
    fn token(conn: &Connection, id: &str, oracle_id: &str, line: &str, year: u32, of: &[&str]) {
        conn.execute(
            "INSERT INTO cards (id, oracle_id, name, name_folded, lang, layout, type_line,
                                set_code, set_name, collector_number, rarity, released_at)
             VALUES (?1, ?2, ?2, ?2, 'en', 'token', ?3, 'tok', 'Tokens', '1', 'common', ?4)",
            params![id, oracle_id, line, format!("{year}-01-01")],
        )
        .unwrap();
        for card in of {
            conn.execute(
                "INSERT INTO card_tokens (card_id, token_id) VALUES (?1, ?2)",
                [card, id],
            )
            .unwrap();
        }
    }

    #[test]
    fn tokens_for_the_cards_of_a_deck() {
        let conn = catalog();
        let d = create_deck(&conn, "Goblins", None).unwrap();
        let add = |board, id: &str| {
            add_card(&conn, &d.id, &Slot::new(board, id), 1).unwrap();
        };
        add(Board::Commander, "krenko");
        add(Board::Main, "guide");
        add(Board::Main, "bolt-m10");
        add(Board::Maybe, "cs");
        assert_eq!(tokens(&conn, &d.id).unwrap(), None, "an older catalog");

        let creature = "Token Creature — Goblin";
        token(&conn, "goblin-1", "goblin", creature, 2012, &["krenko"]);
        token(&conn, "goblin-2", "goblin", creature, 2020, &["guide"]);
        token(&conn, "energy", "energy", "Card", 2016, &["krenko"]);
        token(
            &conn,
            "drake",
            "drake",
            "Token Creature — Drake",
            2016,
            &["cs"],
        );
        // Only listed for the other printing of the bolt.
        token(
            &conn,
            "elemental",
            "elemental",
            "Token Creature — Elemental",
            2020,
            &["bolt-2xm"],
        );
        collection::add(&conn, &collection::Slot::new("goblin-1"), 3).unwrap();

        let got = tokens(&conn, &d.id).unwrap().unwrap();
        let got: Vec<_> = (got.iter())
            .map(|t| {
                let sources = t.sources.join(", ");
                (t.card.id.as_str(), t.marker, sources, t.owned)
            })
            .collect();
        assert_eq!(
            got,
            [
                ("elemental", false, "Lightning Bolt".to_string(), 0),
                (
                    "goblin-2",
                    false,
                    "Goblin Guide, Krenko, Mob Boss".into(),
                    3
                ),
                ("energy", true, "Krenko, Mob Boss".into(), 0),
            ]
        );

        let empty = create_deck(&conn, "Empty", None).unwrap();
        assert_eq!(tokens(&conn, &empty.id).unwrap(), Some(Vec::new()));
        assert!(matches!(tokens(&conn, "nope"), Err(Error::NotFound(_))));
    }
}
